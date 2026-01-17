# Split‑Duplex TCP Relay (Asymmetric L4 Uplink/Downlink)

**Version:** 1.0  
**Status:** Draft reference  
**Audience:** Operators and implementers  
**Non‑goal:** This document is not tied to any specific programming language or software stack.

---

## 1. Background and Demand

We operate a gateway machine **A** that provides unified access to many encrypted proxy servers around the world. The gateway exposes multiple TCP ports, each mapped to a different upstream proxy endpoint:

- `A:port1 → proxy1:proxy_port`
- `A:port2 → proxy2:proxy_port`
- …

All traffic is forwarded as a **raw TCP byte stream** because the proxy protocol payload is already encrypted; intermediaries should not interpret application data.

A user currently reaches **A** through a relay **B**:

- **Download direction**: `A → B → user` is fast (e.g., near 1 Gbps).
- **Upload direction**: `user → B → A` is significantly slower due to ISP/QoS throttling on the uplink path from the user to **B**.

We also have a third machine **C** such that:

- Users can **upload** to **C** at full speed.
- **C** bandwidth is more expensive (both ingress and egress are costlier), so we want to use **C** primarily for upload and avoid carrying bulk downloads on it.

### Core demand

For the user↔gateway segment only, create an **asymmetric** routing model:

- **Uploads** should travel on `user → C → A`.
- **Downloads** should travel on `A → B → user`.

This must work uniformly for all gateway ports (`port1`, `port2`, …) while keeping the user’s proxy client and proxy protocol unchanged (plain TCP connection to a local port).

### Why this must be an L4 solution

A single TCP connection couples both directions into one congestion-control loop and one RTT/loss model. Trying to route a single TCP flow asymmetrically at L3 (e.g., policy routing: data one way via C and ACKs another way via B) mixes path characteristics and can degrade throughput, stability, and latency.

Therefore the design goal is:

> **Use two independent transport connections (L4) for the two directions, and stitch them into one logical full‑duplex stream.**

---

## 2. Requirements

### 2.1 Functional requirements

1. **Transparent to the proxy client**: The user’s proxy client must not change. It connects to `localhost:portX` as it does today.
2. **Raw stream forwarding**: The gateway continues to forward opaque encrypted bytes.
3. **Directional split**:
   - Client→gateway payload (uploads) uses the **C path**.
   - Gateway→client payload (downloads) uses the **B path**.
4. **Per‑port mapping preserved**: `localhost:portX` should correspond to the upstream mapping that was previously provided by `A:portX`.

### 2.2 Non-functional requirements

- **Low intrusion on user**: Running a local TCP forwarder process is acceptable; no kernel TUN/TAP is required.
- **Operational simplicity**: Fewer than ~10 ports are expected; per-port configuration is acceptable.
- **Performance**: High throughput for uploads and downloads along their preferred paths.
- **Robustness**: Sensible timeouts, cleanup of half-open state, and predictable close semantics.

### 2.3 Security assumptions

- Relays **B** and **C** are publicly reachable.
- This is personal/small-scale use; full authentication may be omitted.

Even under this assumption, the design should not accidentally create an open relay or unbounded resource consumption; basic controls are recommended (see §9).

---

## 3. Proposed Architecture: Split‑Duplex Relay

### 3.1 Components

- **User Local Splitter (ULS)**: A local process on the user machine that listens on `127.0.0.1:portX` and behaves like a plain TCP forwarder to the client.
- **Relay B (download rail)**: A dumb TCP forwarder that forwards `B:portX → A:portX`.
- **Relay C (upload rail)**: A dumb TCP forwarder that forwards `C:portX → A:portX`.
- **A Split Gateway (ASG)**: A service on A that listens on `A:portX`, pairs two incoming “rails” into a logical session, connects to the mapped upstream proxy endpoint, and pipes bytes.

### 3.2 Data plane: two rails per logical session

For each client connection to `localhost:portX`, the system creates two TCP rails:

- **Upload rail (U)**: `user → C → A:portX` carries (mostly) client→A payload bytes.
- **Download rail (D)**: `user → B → A:portX` carries (mostly) A→client payload bytes.

The upstream proxy connection remains a normal full-duplex TCP connection:

- **Upstream (P)**: `A → proxyX:proxy_port`.

### 3.3 Stitching behavior

Once rails are paired, ASG forwards bytes as follows:

- Upload direction: `U → P`
- Download direction: `P → D`

ULS forwards between the proxy client connection (**L**, local) and the rails:

- Upload direction: `L → U`
- Download direction: `D → L`

The proxy payload itself remains end-to-end encrypted between the user’s client and the upstream proxy (via A). Only an internal control preface is added on rails to enable pairing.

---

## 4. Why This Meets the Demand

### 4.1 True L4 separation

Uploads and downloads are carried on **different TCP connections** with independent congestion control and RTT/loss measurement. This prevents a poor uplink path (user→B) from constraining the upload congestion window.

### 4.2 Cost control on C

The design ensures bulk download payload flows on the download rail (B). The upload rail (C) will still carry TCP control traffic (ACKs, keepalives, SYN/FIN), but this is typically small relative to payload and aligns with a “not extremely strict” download avoidance requirement.

### 4.3 Minimal change surface

- No changes to proxy protocol.
- No requirement for TUN routing.
- B and C can remain dumb port forwarders.

---

## 5. Session Pairing and Control Plane

Since A receives two independent inbound TCP connections per logical session (one via B, one via C), A must pair them reliably.

### 5.1 Pairing key

A pairing key consists of:

- `portX` (implied by the listener port), and
- a per-session random identifier `conn_id` generated by ULS.

### 5.2 Pairing model

- ULS creates both rails (U and D) and writes a short control preface on each.
- ASG stores “half-sessions” keyed by `conn_id` until both halves are present.
- When both are present, ASG creates the upstream connection and enters forwarding mode.

### 5.3 Readiness gating (recommended)

To avoid buffering complexity (e.g., upstream sends data before D is ready), ASG should only start forwarding after it has:

1. both rails, and
2. a successful upstream connect.

ASG may optionally send a minimal “ready” signal so ULS can delay releasing data from the local client until the stitched session is fully formed.

---

## 6. Port Mapping and Upstream Selection

This system preserves the existing operational model:

- Each `portX` corresponds to a specific upstream proxy endpoint.

On ASG, that mapping can be implemented as a static configuration table:

- `portX → proxyX:proxy_port`

No application-layer parsing is required.

---

## 7. Connection Lifecycle and Semantics

The stitched session should behave like a normal TCP forwarding service from the perspective of the local client.

### 7.1 Half-close behavior

A robust model mirrors standard TCP relay behavior:

- If the client finishes sending (local half-close), ULS stops writing to U; ASG should propagate this as an upstream write shutdown while still relaying downloads until the upstream closes.
- If the upstream closes, ASG stops writing to D; ULS then closes the local connection.

### 7.2 Failure policies

- If the download rail fails, the client cannot receive data; terminate the session.
- If the upload rail fails, the client cannot send data; terminate the session.
- If the upstream connect fails, terminate the session.

### 7.3 Timeouts

Recommended (tunable):

- **Header/preface timeout**: close if the control preface is not received promptly (e.g., seconds).
- **Pairing timeout**: close if the matching rail does not arrive promptly (e.g., 5–10 seconds).
- **Idle timeout** (optional): for environments where long-idle sessions are undesirable.

---

## 8. Observability (Recommended)

Even for personal use, minimal observability helps validate behavior:

- Count of active stitched sessions per port.
- Count of half-sessions waiting for pairing.
- Pairing time distribution (time between first and second rail arrival).
- Bytes forwarded on U and D rails.
- Upstream connect success/failure rates.

This can be logs or metrics; the design does not mandate a specific method.

---

## 9. Safety and Basic Hardening (Recommended)

Although full authentication may be omitted, basic safeguards prevent accidental misuse:

- On **A**, restrict `A:portX` to accept connections only from the known relay source IPs (B and C).
- Use strict preface parsing and short timeouts to avoid resource accumulation.
- Limit maximum pending half-sessions per port (optional).

These controls maintain simplicity while avoiding open relay exposure and unbounded memory/file descriptor growth.

---

## 10. Alternatives Considered (Why Not)

- **L3 policy routing / asymmetric routing on a single TCP socket**: risks degraded TCP performance due to mismatched RTT/loss signals.
- **MPTCP**: may solve the problem elegantly but adds kernel/stack requirements and operational complexity.
- **QUIC/UDP tunneling**: viable but introduces a new transport protocol and additional edge cases (MTU, NAT behavior).
- **Application/proxy protocol changes**: unnecessary since payload is already encrypted and raw stream forwarding is desired.

---

# Appendix A: Split‑Duplex Rail Protocol (SDR v1)

This appendix defines the minimal on‑wire preface carried on each rail. After the preface, the rail is a raw byte stream.

## A.1 Goals

- Pair two TCP connections into one logical session.
- Avoid changing proxy payload.
- Keep parsing trivial and bounded.

## A.2 Transport

- The preface is sent immediately after TCP connect on each rail.
- No additional framing is applied after the preface; subsequent bytes are treated as payload for forwarding.

## A.3 Preface format

All integers are unsigned and encoded in network byte order where applicable.

```
0                   1                   2                   3
0 1 2 3 4 5 6 7 8 9 0 1 2 3 4 5 6 7 8 9 0 1 2 3 4 5 6 7 8 9 0 1
+-------------------------------+-------+-------+----------------+
|           magic "SDPX"         |  ver  | role  |   conn_id ...  |
+-------------------------------+-------+-------+----------------+
|                         conn_id (16 bytes total)               |
+----------------------------------------------------------------+
```

- `magic`: 4 bytes ASCII `SDPX`.
- `ver`: 1 byte, protocol version. v1 = `0x01`.
- `role`: 1 byte.
  - `0x01` = Upload rail (U) (client→A payload).
  - `0x02` = Download rail (D) (A→client payload).
- `conn_id`: 16 bytes random identifier (128-bit) generated by ULS.

Total length: 22 bytes.

## A.4 Pairing rules

- Pairing key is `(listener_port, conn_id)`.
- A session is valid when both roles U and D are present.
- Duplicate arrivals for the same `(port, conn_id, role)` should cause closure of the new arrival or replacement (policy-defined; recommend closing the new one).

## A.5 Readiness gating (optional but recommended)

To avoid buffering while waiting for the other rail or upstream connect:

- ASG may delay forwarding until:
  - U and D are paired, and
  - upstream connection is established.
- ASG may send a single-byte “READY” signal to ULS on one or both rails.

A minimal READY signal (one byte) is sufficient:

- `0x7f` = READY

ULS may withhold forwarding local client bytes until READY is received.

## A.6 Timeouts

Recommended defaults (tunable):

- Preface read timeout: 5 seconds.
- Pairing timeout: 10 seconds.
- Upstream connect timeout: operator-defined (e.g., seconds).

## A.7 Close behavior

- Rails and upstream form a stitched session. If any critical component fails, the session should close to avoid hanging half-sessions.
- Half-close propagation should mimic ordinary TCP relay behavior where possible.

---

# Appendix B: Operational Example (Conceptual)

For each gateway port (e.g., `port1`):

- ULS listens on `127.0.0.1:port1`.
- ULS opens two rails to A:
  - U rail via C
  - D rail via B
- ASG on A pairs rails with `conn_id`, connects to `proxy1:proxy_port`, and forwards:
  - `U→proxy1` and `proxy1→D`.

This preserves the existing “port selects proxy” gateway model while enabling L4-asymmetric transport on the user↔A segment.
