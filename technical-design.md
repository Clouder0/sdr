# Technical Design: Split‑Duplex Relay (SDR)

This document translates `whitepaper.md` into an implementable technical specification for a **low‑latency, high‑throughput, zero‑copy capable** Rust relay.

It defines:
- Roles and responsibilities (ULS, ASG)
- CLI shape and configuration
- On‑wire rail preface (SDR v1)
- Pairing/state machines, timeouts, shutdown behavior
- Data‑plane copy strategy (Linux `splice` zero‑copy + fallback)
- Test strategy and operational guidance

---

## 1) Goals and Non‑Goals

### Goals
- **Transparent to existing proxy clients**: the client still connects to `127.0.0.1:portX` over raw TCP.
- **L4 asymmetric transport**: bulk upload payload prefers the `C` path; bulk download payload prefers the `B` path.
- **Raw byte forwarding**: proxy payload remains opaque/encrypted end‑to‑end.
- **High performance**:
  - Low latency: avoid buffering and avoid extra framing.
  - High throughput: leverage Linux zero‑copy (`splice`) where possible.
  - Predictable resource use: bounded half‑session state and timeouts.

### Non‑Goals (v1)
- Aggregator/single-port mode (many ports multiplexed over one rail) — possible later.
- Strong cryptographic authentication — optional later. v1 relies on allowlisting/ops controls.
- Modifying B/C behavior — they remain simple TCP forwarders.

---

## 2) Deployment Topology (per port)

For each configured port `portX`:

- The user runs **ULS** listening on `127.0.0.1:portX`.
- The user’s proxy client connects to `127.0.0.1:portX` (unchanged).
- ULS opens two outbound TCP connections ("rails"):
  - **Upload rail (U)** via machine **C** to **A:portX**
  - **Download rail (D)** via machine **B** to **A:portX**
- **ASG** on A listens on `A:portX`, pairs the two rails, then connects upstream to `proxyX:proxy_port`.

Data plane (payload only):
- Upload payload: `LocalClient → ULS → U rail → ASG → UpstreamProxy`
- Download payload: `UpstreamProxy → ASG → D rail → ULS → LocalClient`

Control traffic note:
- TCP ACKs/keepalives still flow both ways on each rail, but bulk payload is direction‑split.

---

## 3) Components

### 3.1 ULS (User Local Splitter)
**Purpose**: Present a normal TCP port forward to the local proxy client, while internally using two rails to A.

**Per accepted local connection**:
1. Generate a random `conn_id`.
2. Dial upload rail `U` to `C:portX`.
3. Dial download rail `D` to `B:portX`.
4. Write SDR preface on both rails (same `conn_id`, different `role`).
5. Start two one‑way pumps:
   - `LocalClient → U`
   - `D → LocalClient`

### 3.2 ASG (A Split Gateway)
**Purpose**: Accept rails on `A:portX`, pair them by `conn_id`, connect to the configured upstream proxy endpoint, and forward bytes.

**Per stitched session**:
1. Receive `U` and `D` halves and pair by `(portX, conn_id)`.
2. Connect to upstream `proxyX:proxy_port`.
3. Start two one‑way pumps:
   - `U → Upstream`
   - `Upstream → D`

### 3.3 B / C (Relays)
**Purpose**: Simple raw TCP port forwarding.

- `B:portX → A:portX`
- `C:portX → A:portX`

No awareness of SDR; they are pure L4 forwarders.

---

## 4) CLI and Configuration

### 4.1 CLI shape
Two subcommands are sufficient:

- `sdr uls --config uls.toml`
- `sdr asg --config asg.toml`

(Exact binary name is TBD; the interface should remain stable.)

### 4.2 Configuration model (per-port endpoints)
Given <10 ports, prefer a simple explicit table.

#### ULS config (conceptual)
Global options:
- connection timeouts
- tcp nodelay/keepalive defaults
- copy/pipe buffer tuning

Per port:
- `listen_local` (e.g. `127.0.0.1:10000`)
- `upload_peer` (C side, e.g. `C_IP:10000`)
- `download_peer` (B side, e.g. `B_IP:10000`)

#### ASG config (conceptual)
Global options:
- accept/preface timeouts
- pairing timeouts
- tcp nodelay/keepalive defaults
- copy/pipe buffer tuning

Per port:
- `listen` (e.g. `0.0.0.0:10000`)
- `upstream` (e.g. `proxy1_ip:443`)
- optional allowlists:
  - `allow_upload_from` (recommended: C IP)
  - `allow_download_from` (recommended: B IP)

### 4.3 Notes on config evolution
- v1 assumes “port selects upstream” (same as your current gateway model).
- v2 can optionally introduce aggregator mode where `target_port` is carried in the preface.

---

## 5) SDR v1 On‑Wire Preface (internal only)

After TCP connect on each rail, the initiator (ULS) sends a fixed-size preface.

### 5.1 Preface fields
- `magic`: 4 bytes ASCII: `SDPX`
- `version`: 1 byte, v1 = `0x01`
- `role`: 1 byte
  - `0x01` = Upload rail (U)
  - `0x02` = Download rail (D)
- `conn_id`: 16 bytes random

Total: 22 bytes.

### 5.2 Pairing key
- Pair by `(listener_port, conn_id)`.

### 5.3 Readiness gating (optional)
v1 can function without an explicit READY message if ASG only starts upstream forwarding after both rails are present.

If needed for robustness (e.g. to avoid buffering early upstream bytes), ASG may emit a 1-byte READY marker (`0x7f`) on the U rail. ULS then delays local→U forwarding until READY.

This is **optional** and should be configurable.

---

## 6) Pairing Table and Concurrency

### 6.1 Data structure
Maintain a per-port pairing table keyed by `conn_id`.

Each entry holds:
- optional `U` socket
- optional `D` socket
- insertion timestamp

### 6.2 Algorithm
On accept:
1. Apply a short read deadline and read exactly 22 bytes.
2. Validate magic/version.
3. Classify role (U/D).
4. Insert into pairing table.
5. If both halves exist, remove from table and start a stitched-session task.

### 6.3 Timeouts and cleanup
- Preface timeout: close if preface isn’t received quickly.
- Pairing timeout: periodically scan or schedule expiry for halves older than N seconds.

### 6.4 Duplicate handling
- If an entry already has role U (or D) for the same `conn_id`, reject the new socket.

### 6.5 Minimal hardening without auth
- On ASG, optionally require:
  - role U connections must come from C IP
  - role D connections must come from B IP

---

## 7) Data Plane Copy Strategy (Zero‑Copy First)

The hot path is the two one‑way pumps per stitched session.

### 7.1 Desired properties
- Backpressure: naturally respected by OS socket buffers.
- Minimal allocations: do not allocate per read/write beyond fixed buffers.
- Linux acceleration:
  - Prefer `splice` (socket → pipe → socket) for bulk copying.
  - Fall back to userspace buffered copy if `splice` is unavailable/unsupported.

### 7.2 Zero‑copy approach (Linux)
Use the standard technique:
- Allocate a nonblocking pipe.
- `splice(reader_socket → pipe_write)` then `splice(pipe_read → writer_socket)`.

This matches the mature approach used by Realm’s IO layer (pipe-backed CopyBuffer).

### 7.3 Fallback approach (portable)
A portable buffered copy loop:
- fixed buffer (tunable size)
- read → write loop
- on EOF, shutdown-write on the writer

### 7.4 TCP socket options
Recommended defaults:
- `TCP_NODELAY = true` on all accepted and outbound sockets.
- TCP keepalive enabled with sane defaults (configurable). v1 default is enabled (15s); set to 0 to disable.

---

## 8) Shutdown and Error Semantics

### 8.1 Graceful shutdown (default)
- EOF on `U` implies client finished sending; propagate as upstream write shutdown and continue draining upstream→D.
- EOF on upstream implies server finished; shutdown-write on D and then close.

### 8.2 Brutal shutdown (optional)
Some environments benefit from forceful close when one side stops behaving (e.g., never half-closes). Provide an opt-in “brutal shutdown” mode:
- once either direction completes, close remaining sockets promptly.

### 8.3 Error handling philosophy
- Fail fast per session; do not crash the process.
- Log at appropriate levels; keep hot path minimal.

---

## 9) Operational Guidance

Even without auth, strongly recommend:
- On A, firewall `portX` to only accept from B and C IPs. If you bind publicly and leave allowlists empty, ASG will log a warning.
- Pairing timeouts short enough to avoid half-open buildup.
- Sufficient `nofile` limits for expected concurrency.

---

## 10) Test Strategy

### 10.1 Unit tests
- Preface encode/decode
- Invalid magic/version
- Short read handling

### 10.2 Pairing tests
- U then D pairs correctly
- D then U pairs correctly
- timeout expires halves
- duplicates rejected

### 10.3 Integration tests (local)
Use loopback forwarders to simulate B/C:
- ULS ↔ (simulated B/C forwarders) ↔ ASG ↔ echo server
- Validate that client payload arrives upstream and upstream responses return.

### 10.4 Performance checks
- Run large streaming transfers and confirm:
  - downloads traverse D rail
  - uploads traverse U rail
  - CPU is low on Linux with splice enabled

---

## 11) Versioning and Future Work

Planned evolutions:
- Aggregator mode (single port per rail + `target_port` in preface)
- Optional preface token/HMAC for public deployment
- Better observability (metrics counters)
- Optional per-port connection limits
