# CUDA GPU-PV Guide (`--gpu` / `--gpus all`)

Starting in `v0.4.0` (`v0.4.1` modularized with incremental logs and automatic idle shutdown), `tinbox` supports optional-privilege **CUDA GPU-PV** containers on Windows 10/11 via a persistent **Windows HCS UtilityVM** (`computecore.dll`) and the `dxgkrnl` Linux paravirtualized GPU interface.

Regular `tinbox.exe` and `tinbox-ui.exe` stay strictly unprivileged. Only the optional `TinboxGpuBroker` Windows service (`tinbox gpu install-service`, one-time UAC prompt) manages HCS UtilityVM handles over a SID-secured named pipe (`\\.\pipe\tinbox_gpu_broker`).

---

## Architecture Overview

```text
Windows Host (unprivileged user process)
├── tinbox CLI / tinbox-ui / tinbox compose / tinbox mcp
│       │
│       └── \\.\pipe\tinbox_gpu_broker  (current-user SID SDDL ACL)
│               │
│               └── TinboxGpuBroker (optional Windows service, computecore.dll)
│                       │
│                       ├── HCS UtilityVM (dxgkrnl + built-in EROFS kernel, idle auto-stop)
│                       ├── Dynamic memory scaling up to 256 GiB (64-bit High MMIO window)
│                       ├── HNS NAT / ICS endpoint + AF_HYPERV (-p) port forwarding
│                       ├── Plan9 shares (nvlib, nvlib_pkg, nvdrivers, tinbox_cache, host drives)
│                       └── Unprivileged virtdisk.dll SCSI .vhdx named volumes (up to 64 LUNs)
│                               │
Linux Guest (kernel-gpu-x64.bin, external GPL-2.0-only)
└── tinbox-guestd (static musl)
        ├── /dev/dxg + /usr/lib/wsl/lib (+ overlay) + /usr/lib/wsl/drivers
        ├── RFC 2131 DHCPv4 client (static cmdline fallback)
        ├── ext4-mounted SCSI .vhdx named volumes
        └── O(N) byte-offset chunked log streaming (up to 4 MiB/chunk)
```

---

## Quick Setup & Verified One-Liners

### 1. Check host prerequisites

```powershell
tinbox gpu status
```

Verifies `computecore.dll`, `C:\Windows\System32\lxss\lib` (NVIDIA WDDM/WSL userspace libraries), an Ed25519-verified `dxgkrnl` kernel (`artifacts\kernel-gpu-x64.bin`), and whether `TinboxGpuBroker` is running.

### 2. Fetch the signed GPU-PV kernel & install the optional broker service

```powershell
# Download Ed25519 + SHA-256 verified dxgkrnl + EROFS kernel from jaon13/tinbox-kernels
tinbox gpu fetch-kernel

# One-time optional UAC prompt (required only for --gpu / --gpus all)
tinbox gpu install-service
```

To remove the broker service later:

```powershell
tinbox gpu uninstall-service
```

### 3. Verify GPU access inside an official NVIDIA CUDA image

```powershell
# Full GPU summary table (verified exit 0 on Driver 621.47+)
tinbox run --rm --gpu nvidia/cuda:12.6.0-base-ubuntu24.04 -- nvidia-smi

# Query GPU name, driver version, and VRAM usage as CSV (verified exit 0)
tinbox run --rm --gpu nvidia/cuda:12.6.0-base-ubuntu24.04 -- `
  nvidia-smi --query-gpu=name,driver_version,memory.total,memory.free --format=csv
```

> **Note for older Driver `560.94` users**: See [Known Notes & Troubleshooting](#known-notes--troubleshooting) below if running `560.xx` where bare `nvidia-smi` hits an upstream NVML `display_mode` bug (fixed on `621.47+`).

### 4. Persistent model-cache VHDX volume + port-forwarding workflow

```powershell
# Create an unprivileged dynamic .vhdx-backed volume for model weights / HF cache
tinbox volume create models --size 20480

# Run a GPU workload with persistent storage and forwarded HTTP port
tinbox run -d --name cuda-svc --gpus all `
  -v models:/models `
  -p 18000:8000 `
  nvidia/cuda:12.6.0-base-ubuntu24.04 -- sleep infinity

# Stop the GPU UtilityVM explicitly when finished (otherwise auto-stops when idle)
tinbox gpu stop-vm
```

Control the automatic idle UtilityVM shutdown timeout via `TINBOX_GPU_IDLE_SECS` (defaults to `shared_vm.idle_shutdown_secs`; set `0` to disable).

---

## Measured CUDA & GPU-PV Benchmarks (`v0.4.1`)

Measured live on **Windows 11 x64**, **NVIDIA GeForce MX570 A (4,096 MiB VRAM)**, **Windows Driver `560.94` (CUDA `12.6`)**, using `target\release\tinbox.exe` with `artifacts\kernel-gpu-x64.bin` (`6.18.68.2-microsoft-standard-WSL2`) and `nvidia/cuda:12.6.0-base-ubuntu24.04` / `python:3.12-slim`.

### Startup & Host RAM Footprint (`tinbox --gpu` vs WSL2 Idle Baseline)

| Metric | `tinbox v0.4.1` (`--gpu` HCS UtilityVM) | WSL2 (`docker-essence-alpine` idle) | Notes |
|---|---:|---:|---|
| Cold VM boot → command | **2,501.7 ms** med (`2,490.5–4,820.0 ms`, 3×) | 4,971.5 ms (`uname -r`, 1×) | `tinbox` ran `nvidia-smi -L`; **~2× faster** |
| Warm container round-trip (`nvidia-smi -L`, 5×) | **183.4 ms** med (`190.2 ms` avg) | — | Range `158.1–234.4 ms`, `5/5` exit 0 |
| Host RAM (`vmmem*` + `vmwp`) WorkingSet | **262.13 MB** (`240.02 + 22.11 MB`) | 1,041.66 MB (`1,013.89 + 27.77 MB`) | `tinbox` running `nvidia/cuda:12.6.0-base-ubuntu24.04`; **~4× lighter** |
| Host RAM (`vmmem*` + `vmwp`) Private | **294.84 MB** (`284.63 + 10.21 MB`) | 1,118.94 MB (`1,100.93 + 18.01 MB`) | Measured via `Get-Process` |

### CUDA Driver API Overhead (`libcuda.so.1` vs Native Windows `nvcuda.dll`)

Pure `ctypes` CUDA Driver API benchmark (identical Python script executed on both native Windows host `Python 3.14.5` and inside `tinbox --gpu python:3.12-slim`) on **Windows Driver `621.47` (`CUDA UMD 13.5`)**:

| Metric | Native Windows (`nvcuda.dll`) | `tinbox --gpu` (`libcuda.so.1`) | Delta |
|---|---:|---:|---|
| Context init (`cuInit` + `cuCtxCreate_v2`) | 2,137.30 ms | 895.44 ms | First cold init post-driver update |
| PTX FMA compute (`34.36 GFLOP`, 10× med) | 6.522 ms (`5,268.1 GFLOP/s`) | **6.450 ms** (`5,327.4 GFLOP/s`) | **~0% overhead** (within noise) |
| PTX FMA wall time (10× med) | 6.689 ms | **6.670 ms** | **~0% overhead** |
| Pinned H2D (`64 MiB` async, 20× med) | 5.66 GiB/s event / 5.62 wall (`11.050 ms`) | **5.72 GiB/s** event / 5.58 wall (`10.918 ms`) | **+1.1% event / -0.7% wall (~0%)** |
| Pinned D2H (`64 MiB` async, 20× med) | 6.04 GiB/s event / 5.99 wall (`10.352 ms`) | 5.57 GiB/s event / 5.43 wall (`11.228 ms`) | -7.8% event / -9.3% wall |
| Pinned H2D pipelined (`512 MiB`, `8×64 MiB`, 5× med) | 5.66 GiB/s event / 5.65 wall (`88.371 ms`) | **5.74 GiB/s** event / **5.73** wall (`87.071 ms`) | **+1.4% (~0% overhead)** |
| Pinned D2H pipelined (`512 MiB`, `8×64 MiB`, 5× med) | 6.07 GiB/s event / 6.06 wall (`82.430 ms`) | 5.53 GiB/s event / 5.48 wall (`90.475 ms`) | -8.9% event / -9.6% wall |
| Pageable H2D / D2H (`64 MiB` sync, 20× med) | 5.29 / 5.61 GiB/s (`11.819 / 11.133 ms`) | 3.95 / 3.91 GiB/s (`15.806 / 15.964 ms`) | -25.3% / -30.3% (staging copy) |

Guest Linux Transparent Huge Pages (`/sys/kernel/mm/transparent_hugepage/enabled`) are built into `kernel-gpu-x64.bin` and default to `madvise` (`2048 kB` hugepages; `always` is intentionally not forced to preserve low idle RAM).

*(Previously on Driver `560.94` / CUDA `12.6`: native FMA `7.140 ms` / `4,812.4 GFLOP/s` vs `tinbox --gpu` `6.949 ms` / `4,944.8 GFLOP/s`, pageable H2D `5.28` vs `4.82 GiB/s`, D2H `5.09` vs `4.77 GiB/s`.)*

### HCS SCSI VHDX Named Volume Throughput (512 MiB `dd` Model-Loading Proxy)

Volume created with `tinbox volume create bench-models --size 2048` and attached via `-v bench-models:/models`:

| Operation | Elapsed | Throughput | Notes |
|---|---:|---:|---|
| Sequential write (`bs=1M count=512 conv=fsync`) | 0.4065 s | **1.3 GB/s** | Fresh write flushed via `fsync` |
| Cold sequential read (fresh UtilityVM) | 0.1943 s | **2.8 GB/s** | `tinbox gpu stop-vm` run before read |
| Warm sequential read (guest page cache) | 0.0564 s | **9.5 GB/s** | Immediate second read |

*(Peak `fsync` throughput varies with SSD queue depth and transfer size; up to `1.8 GB/s` was observed on larger `v0.4.0` writes.)*

---

## Platform Support Matrix

| Target Platform | Status | Notes |
|---|---|---|
| Windows 10/11 x64 + NVIDIA WDDM/WSL Driver | **Verified** | Tested on GeForce MX570 A (`621.47`, CUDA UMD `13.5`); bare `nvidia-smi` exits `0` and `libcuda.so.1` compute runs at native speed |
| Windows 11 ARM64 (`aarch64`, UEFI `VmbFs`, `linux/arm64` EROFS) | **Experimental Preview (Hardware-Unverified)** | CI-built (`windows-11-arm` packaging + `kernel-gpu-arm64.bin` workflow); awaiting physical ARM64 GPU hardware validation |

---

## Known Notes & Troubleshooting

- **Bare `nvidia-smi` segfault (`exit 139`) on older Driver `560.94` (fixed on `621.47+`)**:
  - Verified fixed after upgrading the Windows host driver from `560.94` to **`621.47`** (`NVIDIA-SMI 620.85.01`, `CUDA UMD 13.5`): bare `nvidia-smi` inside `tinbox --gpu nvidia/cuda:12.6.0-base-ubuntu24.04` now prints the full table and exits `0`.
  - On older `560.94` (`560.35.02` NVML) on Optimus/headless `GeForce MX570 A`, querying `display_mode` / `display_active` hit a NULL-pointer dereference in `libnvidia-ml.so.1` (`offset 0x86fe1`, fault `0x181d0` after `dxgkio_query_adapter_info: Ioctl failed: -22`). A 1:1 cross-check inside Microsoft's official WSL2 (`6.18.58.1`) reproduced the **byte-identical** crash, confirming it was an upstream NVIDIA `560.94` bug rather than a `tinbox` issue. On `560.94`, use `nvidia-smi -L` or `--query-gpu=...`, or upgrade to `621.47+`.
- **No GPU found or `TinboxGpuBroker` stopped**: Run `tinbox gpu status` to verify `computecore.dll`, `C:\Windows\System32\lxss\lib`, `artifacts\kernel-gpu-x64.bin`, and broker pipe status.
- **Note on WSL2 baseline comparison**: The WSL2 distro installed on the test machine (`docker-essence-alpine`) is musl-based so the startup/RAM table compares its idle VM boot and host RAM footprint; the bare `nvidia-smi` cross-check above was performed via a glibc `nvidia/cuda:12.6.0-base-ubuntu24.04` overlay chroot inside WSL2.
