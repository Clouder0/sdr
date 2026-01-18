# SDR — Split‑Duplex Relay

SDR is a high‑performance TCP relay that enables **asymmetric transport at Layer 4**.

It solves a common real-world problem:

- Your download path (A → B → user) is fast.
- Your upload path (user → B → A) is slow (QoS / throttling).
- You have another relay C where user uploads are fast, but you want to avoid sending bulk downloads through C.

SDR keeps your proxy protocol unchanged (raw encrypted TCP). Internally it creates **two TCP connections (“rails”)** per session:

- **Upload rail (U):** user → C → A (carries almost all client→server payload)
- **Download rail (D):** user → B → A (carries almost all server→client payload)

This is a true L4 split: uploads and downloads use separate congestion-control loops.

---

## Components

You run two SDR processes:

- **ULS (User Local Splitter)** on the user machine
  - Listens on `127.0.0.1:portX` (your proxy client connects here)
  - Opens two outbound rails: one to C (upload), one to B (download)

- **ASG (A Split Gateway)** on machine A
  - Listens on `A:portX`
  - Pairs the two rails and forwards raw bytes to the upstream proxy endpoint for that port

Machines **B** and **C** remain simple TCP forwarders:

- `B:portX -> A:portX`
- `C:portX -> A:portX`

---

## Quick Start

### 1) Build

- `cargo build --release`

The binary is `target/release/sdr`.

### 2) Run ASG on Machine A

Create `asg.toml`:

```toml
[options]
# 0 disables keepalive. Default is 15s if omitted.
tcp_keepalive_secs = 15

[[endpoints]]
listen = "0.0.0.0:10000"
upstream = "proxy1.example.com:443"

# Strongly recommended when B/C ports are public:
# Only accept upload rails from C and download rails from B.
allow_upload_from = ["C_PUBLIC_IP"]
allow_download_from = ["B_PUBLIC_IP"]
```

Run:

- `./sdr asg --config asg.toml`

### 3) Set up simple forwarders on B and C

Any TCP forwarder works. Conceptually:

- On **B**: forward `B:10000 -> A:10000`
- On **C**: forward `C:10000 -> A:10000`

(If you use `gost`, configure equivalent TCP port forwards.)

### 4) Run ULS on the user machine

Create `uls.toml`:

```toml
[options]
# Enable keepalive by default (15s) unless overridden.

[[endpoints]]
listen_local = "127.0.0.1:10000"
upload_peer = "C_PUBLIC_IP:10000"
download_peer = "B_PUBLIC_IP:10000"
```

Run:

- `./sdr uls --config uls.toml`

### 5) Point your proxy client at localhost

Configure your existing client to connect to:

- `127.0.0.1:10000`

No proxy protocol changes are required.

---

## How it Works (short)

For each incoming TCP connection on `127.0.0.1:portX`, ULS creates two TCP rails and sends a tiny internal preface to ASG on both rails:

- Magic/version
- Role (U or D)
- 128-bit random connection id

After that, SDR forwards raw bytes:

- Payload upload: `local_client -> U rail -> ASG -> upstream`
- Payload download: `upstream -> ASG -> D rail -> local_client`

TCP control traffic (ACK/keepalive) still flows in both directions on each rail, but bulk payload is direction-split.

---

## Safety Notes

- If you bind ASG on a public address and leave allowlists empty, ASG will log a warning.
- For real deployments, firewall `A:portX` to only accept from `{B_IP, C_IP}`.
- This project does not implement cryptographic authentication in v1.

---

## Performance Notes

- On Linux, SDR attempts **zero-copy** forwarding using `splice(2)` and falls back to buffered copy if not supported.
- `TCP_NODELAY` is enabled by default.
- `tcp_keepalive_secs` defaults to `15` if omitted (set to `0` to disable).

---

## Tests

- `cargo test`
- `cargo test --release`

Integration tests:

- `cargo test --test end_to_end`
- `cargo test --test robustness`

---

## Documents

- `whitepaper.md`: problem statement and high-level design
- `technical-design.md`: concrete technical spec for implementation
