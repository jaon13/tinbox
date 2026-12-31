(() => {
  "use strict";

  const I18N = {
    en: {
      "nav.features": "Features",
      "nav.benchmarks": "Benchmarks",
      "nav.gui": "Desktop UI",
      "nav.mcp": "MCP",
      "nav.docs": "Docs",
      "nav.wiki": "Wiki",
      "nav.security": "Security",
      "hero.title": "Native Windows MicroVM Container Engine",
      "hero.sub": "Persistent Shared OpenVMM VM (12.88 GiB/s br0/veth, 139 MB for 5 containers), optional CUDA GPU-PV (--gpu / 1.8 GB/s SCSI VHDX), Windows ARM64 preview, MCP server (17 tools), and native Rust UI.",
      "hero.cta_quick": "Quickstart",
      "hero.cta_rel": "Download v0.5.0",
      "hero.cta_mcp": "MCP Setup",
      "hero.cta_wiki": "Wiki",
      "hero.cta_video": "▶ Watch Demo (24s)",
      "demo.kicker": "24s Launch Teaser",
      "demo.title": "See tinbox in Action",
      "demo.play_aria": "Play 24-second tinbox demo video",
      "stat.1": "br0/veth Peak (64 MiB)",
      "stat.2": "SCSI VHDX fsync Write",
      "stat.3": "Host RAM · 5 Containers",
      "stat.4": "MCP · 5 Res · 4 Prompts",
      "hero.frame_label": "tinbox-ui · Native egui/eframe Desktop GUI",
      "feat.kicker": "Architecture",
      "feat.title": "Shared OpenVMM VM by default. CUDA GPU-PV & full isolation on demand.",
      "feat.desc": "Everyday containers share one lightweight OpenVMM Linux VM over br0/veth networking. Pass --gpu / --gpus all for HCS CUDA GPU-PV, or --isolate for a dedicated kernel sandbox.",
      "feat.c1.tag": "Default Mode",
      "feat.c1.title": "Persistent Shared VM",
      "feat.c1.body": "Single OpenVMM daemon with mutex race protection, br0/veth bridge, dynamic -p port forwarding, and automatic idle shutdown.",
      "feat.c2.tag": "CUDA GPU-PV",
      "feat.c2.title": "--gpu & 1.8 GB/s SCSI VHDX",
      "feat.c2.body": "Optional TinboxGpuBroker + HCS UtilityVM (/dev/dxg, Plan9 -v, AF_HYPERV -p, O(N) log stream) integrated across CLI, GUI, Compose, and MCP.",
      "feat.c3.tag": "AI Native",
      "feat.c3.title": "MCP Server (17 Tools)",
      "feat.c3.body": "Zero-dep Rust JSON-RPC 2.0 server with 17 tools (incl. tinbox_gpu_status), 5 resources (incl. tinbox://gpu), 4 prompts, and SKILL.md.",
      "feat.c4.tag": "ARM64 & Packaging",
      "feat.c4.title": "ARM64 Preview & TinPack",
      "feat.c4.body": "Windows ARM64 UEFI VmbFs preview with __arm64 EROFS cache, plus zero-VC++-DLL Inno Setup and TinPack installers.",
      "feat.c5.tag": "Native UI & CLI",
      "feat.c5.title": "Desktop GUI, Compose & Pipe API",
      "feat.c5.body": "5-language Dark/Light GUI with GPU-PV card & badges, Compose gpu/gpus support, OCI search/auto-pull, and Docker API v1.45.",
      "feat.c6.tag": "Compliance",
      "feat.c6.title": "Strict License Separation",
      "feat.c6.body": "Zero GPL crates enforced by cargo-deny. External GPL-2.0-only kernels (incl. dxgkrnl) are verified with Ed25519 + SHA-256.",
      "bench.kicker": "Benchmarks",
      "bench.title": "Idle Release Benchmarks vs WSL2",
      "bench.desc": "Measured on Windows 11 at idle CPU (3% → 12%) comparing tinbox Shared VM against WSL2 kernel 6.18.58.1.",
      "bench.b1": "Container↔Container br0/veth (64 MiB × 10)",
      "bench.b2": "Container↔Container br0/veth (256 MiB × 10)",
      "bench.b3": "Host Dynamic -p Forward (64 MiB × 5)",
      "bench.b4": "br0/veth TCP RTT (lower is better)",
      "bench.s1": "5 Containers Total Host RAM",
      "bench.s2": "exec echo (avg, 10×)",
      "bench.s3": "tinbox vm stop teardown",
      "bench.s4": "MCP tools/list overhead",
      "bench.foot": "Additional highlights: HCS SCSI VHDX fsync write 1.8 GB/s (live-verified v0.4.0) · WHPX cold boot 115.78 ms (P50) · CoW snapshot restore 22.86 ms (WHPX) / 33.30 ms (OpenVMM) · zlib-rs EROFS build 118.35 ms (redis:7-alpine).",
      "gui.kicker": "Desktop GUI",
      "gui.title": "OrbStack-style Native Windows Interface",
      "gui.desc": "Toggle Dark/Light in the top bar to switch all 6 live screenshots between real Dark and Light builds of tinbox-ui.exe.",
      "gui.t.containers": "Containers",
      "gui.t.images": "Images & Registry",
      "gui.t.compose": "Compose Stacks",
      "gui.t.network": "Network Topology",
      "gui.t.snapshots": "Snapshots & Palette",
      "gui.t.settings": "4-Tab Settings",
      "gui.c.containers": "Unified view across Shared VM and isolated microVMs with Info, live Stats, Logs, and Exec tabs.",
      "gui.c.images": "8 Quick Picks, on-demand search (docker.io / quay.io), tag selector, and neutral monogram badges.",
      "gui.c.compose": "Split-pane Compose stack management with private mesh status and per-service controls.",
      "gui.c.network": "4-layer container-edge-dot port topology with hover pop-tips and read-only SSH remote hosts.",
      "gui.c.snapshots": "Instant CoW VM snapshots paired with the Ctrl+K keyboard command palette.",
      "gui.c.settings": "4 clean tabs (General, Engine, Registry, Advanced), all-tabs search, theme selector, and security card.",
      "mcp.kicker": "AI Agent Control",
      "mcp.title": "Standard MCP stdio Server (tinbox mcp)",
      "mcp.desc": "Zero extra dependencies. Run tinbox mcp --print-config or copy the snippet for your client below.",
      "mcp.tools_title": "15 Annotated Tools",
      "mcp.legend": "Green = readOnly · Blue = mutating · Amber = destructive",
      "mcp.res_title": "5 Read-Only Resources",
      "mcp.prompts_title": "4 Workflow Prompts & Agent Skill",
      "mcp.prompts_desc": "Built-in prompts/list & prompts/get plus SKILL.md for Shared VM defaults, GPU-PV (tinbox_gpu_status / tinbox_run gpu), safe debugging, and cleanup.",
      "docs.kicker": "Documentation",
      "docs.title": "Install & Get Started in Minutes",
      "docs.desc": "Pick your preferred Windows install method below, or browse the complete GitHub Wiki and Markdown guides.",
      "docs.wiki_link": "Open GitHub Wiki →",
      "docs.t.quick": "Quickstart",
      "docs.t.cli": "CLI Reference",
      "docs.t.svm": "Shared VM",
      "docs.t.reg": "Registry Security",
      "docs.t.lic": "License & Signing",
      "inst.t.exe": "Windows Installer (.exe)",
      "inst.t.tinpack": "TinPack Installer",
      "inst.t.winget": "WinGet",
      "inst.t.cargo": "Cargo (crates.io)",
      "inst.t.zip": "Portable ZIP (x64 / ARM64)",
      "doc.q.title": "Install tinbox (Windows 10/11 x64 · ARM64 Preview)",
      "doc.q.body": "v0.3.1+ uses static MSVC CRT linking, so no separate VC++ runtime is required. After installing, fetch the external Ed25519-verified Linux kernels once via setup-runtime.ps1 (or tinbox gpu fetch-kernel for CUDA GPU-PV).",
      "doc.cli.title": "Core CLI Commands",
      "doc.cli.body": "Docker-familiar commands extended with Shared VM lifecycle, OCI registry search, and standard MCP stdio mode.",
      "doc.svm.title": "Shared OpenVMM VM vs --isolate",
      "doc.svm.body": "Choose the persistent Shared VM for speed and low memory, or pass --isolate when you need a dedicated Linux kernel per container.",
      "doc.svm.th1": "Property",
      "doc.svm.th2": "Shared VM (default)",
      "doc.svm.th3": "Isolated (--isolate)",
      "doc.svm.r1c1": "Kernel sharing",
      "doc.svm.r1c2": "Single Linux kernel (namespaces + cgroups)",
      "doc.svm.r1c3": "Dedicated kernel per container",
      "doc.svm.r2c1": "5-container host RAM",
      "doc.svm.r2c3": "Multiplied per VM",
      "doc.svm.r3c1": "Container↔Container",
      "doc.svm.r3c2": "Linux br0/veth (12.88 GiB/s peak)",
      "doc.svm.r3c3": "User-space mesh / AF_UNIX",
      "doc.svm.r4c1": "CoW VM snapshots",
      "doc.svm.r4c2": "Use --isolate",
      "doc.svm.r4c3": "Supported (WHPX & OpenVMM)",
      "doc.reg.title": "Local Credential Storage & Transparency",
      "doc.reg.p1": "tinbox connects directly to OCI registries over HTTPS. Credentials are saved only when you log in inside ~/.tinbox/auth.json (with TINBOX_AUTH_FILE override and read-only ~/.docker/config.json fallback).",
      "doc.reg.p2": "Secrets are redacted in Debug output and never sent to any proxy. Neutral monogram badges (D, G, Q, R) avoid redistributing third-party trademarks.",
      "doc.lic.title": "License Boundary & Code Signing",
      "doc.lic.p1": "tinbox and tinbox-ui are dual-licensed under MIT OR Apache-2.0 with zero GPL/AGPL crates (enforced by cargo-deny). External GPL-2.0-only Linux guest kernels live in jaon13/tinbox-kernels and are verified with Ed25519 + SHA-256.",
      "doc.lic.p2": "Free code signing application submitted to SignPath Foundation. See README.md#code-signing-policy for signing roles and privacy policy.",
      "sec.kicker": "Trust & Licensing",
      "sec.title": "Transparent, Direct, Permissively Licensed",
      "sec.c1.title": "Direct Registry HTTPS",
      "sec.c1.body": "Local ~/.tinbox/auth.json with read-only ~/.docker/config.json fallback. Zero proxy servers, zero telemetry, redacted logs.",
      "sec.c2.title": "SignPath Code Signing",
      "sec.c2.body": "Free OSS Authenticode signing via SignPath Foundation. See the code signing policy for details; zero outbound traffic without user request.",
      "sec.c3.title": "External Kernel Boundary",
      "sec.c3.body": "MIT OR Apache-2.0 engine code. External GPL-2.0-only Linux kernels are downloaded separately and Ed25519 verified.",
      "foot.note": "MIT OR Apache-2.0 · No GPL-2.0-only Linux kernel binary is bundled in this repository."
    },
    ko: {
      "nav.features": "기능",
      "nav.benchmarks": "벤치마크",
      "nav.gui": "데스크톱 UI",
      "nav.mcp": "MCP",
      "nav.docs": "문서",
      "nav.wiki": "위키",
      "nav.security": "보안",
      "hero.title": "네이티브 Windows MicroVM 컨테이너 엔진",
      "hero.sub": "상주형 Shared OpenVMM VM(br0/veth 12.88 GiB/s · 5컨테이너 139 MB), 선택형 CUDA GPU-PV(--gpu · 1.8 GB/s SCSI VHDX), Windows ARM64 프리뷰, MCP 서버(17도구)와 네이티브 Rust GUI를 통합했습니다.",
      "hero.cta_quick": "빠른 시작",
      "hero.cta_rel": "v0.5.0 다운로드",
      "hero.cta_mcp": "MCP 설정",
      "hero.cta_wiki": "위키",
      "hero.cta_video": "▶ 24초 데모 영상",
      "demo.kicker": "24초 런칭 데모",
      "demo.title": "24초 만에 보는 tinbox",
      "demo.play_aria": "24초 tinbox 데모 영상 재생",
      "stat.1": "br0/veth 최고 (64 MiB)",
      "stat.2": "SCSI VHDX fsync 쓰기",
      "stat.3": "5컨테이너 총 호스트 RAM",
      "stat.4": "MCP 도구 · 리소스 5 · 프롬프트 4",
      "hero.frame_label": "tinbox-ui · 네이티브 egui/eframe 데스크톱 GUI",
      "feat.kicker": "아키텍처",
      "feat.title": "기본은 Shared OpenVMM VM, 필요 시 CUDA GPU-PV 및 완전 격리 MicroVM.",
      "feat.desc": "일상 컨테이너는 단일 OpenVMM Linux VM의 br0/veth 위에서 가볍게 실행하고, --gpu / --gpus all로 HCS CUDA GPU-PV를, --isolate로 독립 커널 샌드박스를 선택할 수 있습니다.",
      "feat.c1.tag": "기본 모드",
      "feat.c1.title": "상주형 Shared VM",
      "feat.c1.body": "뮤텍스 보호 단일 데몬, br0/veth 브리지, 동적 -p 포트 포워딩, 유휴 자동 종료를 기본 제공합니다.",
      "feat.c2.tag": "CUDA GPU-PV",
      "feat.c2.title": "--gpu & 1.8 GB/s SCSI VHDX",
      "feat.c2.body": "선택형 TinboxGpuBroker + HCS UtilityVM(/dev/dxg, Plan9 -v, AF_HYPERV -p, O(N) 로그 스트리밍)을 CLI·GUI·Compose·MCP에 통합했습니다.",
      "feat.c3.tag": "AI 네이티브",
      "feat.c3.title": "MCP 서버 (도구 15개)",
      "feat.c3.body": "의존성 0의 순수 Rust JSON-RPC 2.0 서버(도구 15 · 리소스 5 · 프롬프트 4)와 공용 SKILL.md를 포함합니다.",
      "feat.c4.tag": "ARM64 & 패키징",
      "feat.c4.title": "ARM64 프리뷰 & TinPack",
      "feat.c4.body": "Windows ARM64 UEFI VmbFs 프리뷰(__arm64 EROFS 캐시)와 VC++ DLL 없는 Inno Setup · TinPack 인스톨러를 제공합니다.",
      "feat.c5.tag": "네이티브 UI & CLI",
      "feat.c5.title": "데스크톱 GUI · Compose · Pipe API",
      "feat.c5.body": "5개 언어 다크/라이트 GUI(GPU-PV 카드·배지), Compose gpu/gpus 지원, OCI 검색/자동 Pull, Docker API v1.45를 지원합니다.",
      "feat.c6.tag": "컴플라이언스",
      "feat.c6.title": "엄격한 라이선스 분리",
      "feat.c6.body": "cargo-deny로 GPL 크레이트를 0건 유지하며, 외부 Linux 커널(dxgkrnl 포함)은 Ed25519 + SHA-256으로 검증합니다.",
      "bench.kicker": "벤치마크",
      "bench.title": "유휴 상태 릴리스 벤치마크 (WSL2 비교)",
      "bench.desc": "Windows 11 유휴 CPU(3% → 12%)에서 tinbox Shared VM과 WSL2 커널 6.18.58.1을 직접 비교한 결과입니다.",
      "bench.b1": "컨테이너 간 br0/veth (64 MiB × 10)",
      "bench.b2": "컨테이너 간 br0/veth (256 MiB × 10)",
      "bench.b3": "호스트 동적 -p 포워딩 (64 MiB × 5)",
      "bench.b4": "br0/veth TCP RTT (낮을수록 우수)",
      "bench.s1": "5컨테이너 총 호스트 RAM",
      "bench.s2": "exec echo (평균, 10회)",
      "bench.s3": "tinbox vm stop 종료",
      "bench.s4": "MCP tools/list 지연",
      "bench.foot": "추가 지표: HCS SCSI VHDX fsync 쓰기 1.8 GB/s (v0.4.0 실측) · WHPX 콜드 부트 115.78 ms (P50) · CoW 스냅샷 복원 22.86 ms (WHPX) / 33.30 ms (OpenVMM) · zlib-rs EROFS 빌드 118.35 ms (redis:7-alpine).",
      "gui.kicker": "데스크톱 GUI",
      "gui.title": "OrbStack 스타일 네이티브 Windows 인터페이스",
      "gui.desc": "상단 다크/라이트 버튼을 누르면 실제 tinbox-ui.exe 스크린샷 6장이 모두 해당 테마로 즉시 전환됩니다.",
      "gui.t.containers": "컨테이너",
      "gui.t.images": "이미지 & 검색",
      "gui.t.compose": "Compose 스택",
      "gui.t.network": "네트워크 토폴로지",
      "gui.t.snapshots": "스냅샷 & 팔레트",
      "gui.t.settings": "4탭 설정",
      "gui.c.containers": "Shared VM과 격리 microVM을 통합 표시하며 Info · Stats · Logs · Exec 탭을 제공합니다.",
      "gui.c.images": "Quick Picks 8종, 버튼 클릭 검색(docker.io / quay.io), 태그 선택, 중립 모노그램 배지를 제공합니다.",
      "gui.c.compose": "프라이빗 메시 상태와 서비스별 제어를 지원하는 분할 화면 Compose 스택 뷰입니다.",
      "gui.c.network": "컨테이너 외곽 점 기반 4계층 포트 토폴로지와 읽기 전용 SSH 원격 호스트 조회를 지원합니다.",
      "gui.c.snapshots": "즉시 복원 CoW 스냅샷과 Ctrl+K 키보드 커맨드 팔레트를 함께 제공합니다.",
      "gui.c.settings": "일반 · 엔진 · 레지스트리 · 고급 4개 탭과 전체 검색, 테마 전환, 보안 카드로 정리했습니다.",
      "mcp.kicker": "AI 에이전트 제어",
      "mcp.title": "표준 MCP stdio 서버 (tinbox mcp)",
      "mcp.desc": "추가 의존성 없이 tinbox mcp --print-config를 실행하거나 아래 클라이언트별 설정을 복사해 연결하세요.",
      "mcp.tools_title": "주석 포함 도구 15개",
      "mcp.legend": "초록 = 읽기 전용 · 파랑 = 상태 변경 · 주황 = 삭제/주의",
      "mcp.res_title": "읽기 전용 리소스 5개",
      "mcp.prompts_title": "워크플로우 프롬프트 4개 & Agent Skill",
      "mcp.prompts_desc": "내장 prompts/list · get과 SKILL.md로 Shared VM 기본값, GPU-PV(tinbox_gpu_status / tinbox_run gpu), 비파괴 디버깅, 안전한 정리 규칙을 제공합니다.",
      "docs.kicker": "문서",
      "docs.title": "몇 분 만에 설치하고 시작하기",
      "docs.desc": "원하는 Windows 설치 방식을 선택하거나, GitHub 위키와 상세 Markdown 가이드를 확인하세요.",
      "docs.wiki_link": "GitHub 위키 열기 →",
      "docs.t.quick": "빠른 시작",
      "docs.t.cli": "CLI 요약",
      "docs.t.svm": "Shared VM",
      "docs.t.reg": "레지스트리 보안",
      "docs.t.lic": "라이선스 & 서명",
      "inst.t.exe": "Windows 인스톨러 (.exe)",
      "inst.t.tinpack": "TinPack 인스톨러",
      "inst.t.winget": "WinGet",
      "inst.t.cargo": "Cargo (crates.io)",
      "inst.t.zip": "포터블 ZIP (x64 / ARM64)",
      "doc.q.title": "tinbox 설치 (Windows 10/11 x64 · ARM64 프리뷰)",
      "doc.q.body": "v0.3.1부터 정적 MSVC CRT로 링크되어 별도 VC++ 런타임이 필요 없습니다. 설치 후 setup-runtime.ps1로 Ed25519 서명된 외부 Linux 커널을 받으세요(CUDA GPU-PV는 tinbox gpu fetch-kernel).",
      "doc.cli.title": "핵심 CLI 명령어",
      "doc.cli.body": "익숙한 Docker 스타일 명령에 Shared VM 관리, OCI 레지스트리 검색, 표준 MCP 모드를 통합했습니다.",
      "doc.svm.title": "Shared OpenVMM VM vs --isolate",
      "doc.svm.body": "빠른 속도와 낮은 메모리가 필요하면 기본 Shared VM을, 컨테이너별 독립 커널 격리가 필요하면 --isolate를 사용하세요.",
      "doc.svm.th1": "항목",
      "doc.svm.th2": "Shared VM (기본)",
      "doc.svm.th3": "격리 모드 (--isolate)",
      "doc.svm.r1c1": "커널 공유",
      "doc.svm.r1c2": "단일 Linux 커널 (네임스페이스 + cgroups)",
      "doc.svm.r1c3": "컨테이너별 독립 커널",
      "doc.svm.r2c1": "5컨테이너 호스트 RAM",
      "doc.svm.r2c3": "VM 수만큼 증가",
      "doc.svm.r3c1": "컨테이너 간 통신",
      "doc.svm.r3c2": "Linux br0/veth (최고 12.88 GiB/s)",
      "doc.svm.r3c3": "유저스페이스 메시 / AF_UNIX",
      "doc.svm.r4c1": "CoW VM 스냅샷",
      "doc.svm.r4c2": "--isolate 사용",
      "doc.svm.r4c3": "지원 (WHPX & OpenVMM)",
      "doc.reg.title": "로컬 자격증명 저장 & 보안 투명성",
      "doc.reg.p1": "tinbox는 OCI 레지스트리와 직접 HTTPS로 통신합니다. 로그인 정보는 ~/.tinbox/auth.json에만 저장되며 ~/.docker/config.json은 읽기 전용 폴백으로만 참조합니다.",
      "doc.reg.p2": "비밀 값은 Debug 로그에서 자동 마스킹되며 중계 서버를 거치지 않습니다. 중립 모노그램 배지(D, G, Q, R)로 제3자 상표를 재배포하지 않습니다.",
      "doc.lic.title": "라이선스 경계 & 코드 서명",
      "doc.lic.p1": "tinbox와 tinbox-ui는 MIT OR Apache-2.0이며 GPL/AGPL 크레이트는 0건입니다(cargo-deny 검증). 외부 GPL-2.0-only 커널은 jaon13/tinbox-kernels에서 Ed25519 + SHA-256으로 검증해 받습니다.",
      "doc.lic.p2": "SignPath Foundation 무료 오픈소스 Authenticode 서명을 신청했습니다. 세부 정책과 역할은 README.md#code-signing-policy에서 확인할 수 있으며, 사용자 요청 없이 외부로 데이터를 전송하지 않습니다.",
      "sec.kicker": "신뢰 & 라이선스",
      "sec.title": "투명한 직접 연결, 허용적 라이선스",
      "sec.c1.title": "레지스트리 직접 HTTPS",
      "sec.c1.body": "로컬 ~/.tinbox/auth.json과 읽기 전용 ~/.docker/config.json 폴백. 중계 서버·텔레메트리 없음, 로그 자동 마스킹.",
      "sec.c2.title": "SignPath 코드 서명",
      "sec.c2.body": "SignPath Foundation 무료 오픈소스 서명 신청 완료. 세부 정책은 README를 참고하세요. 요청 없는 외부 전송 없음.",
      "sec.c3.title": "외부 커널 경계",
      "sec.c3.body": "엔진은 MIT OR Apache-2.0, GPL-2.0-only Linux 커널은 별도 배포 후 Ed25519 서명 검증.",
      "foot.note": "MIT OR Apache-2.0 · GPL-2.0-only Linux 커널 바이너리는 이 저장소에 포함되지 않습니다."
    }
  };

  const INSTALL_METHODS = {
    exe: {
      labelEn: "Windows Installer · Inno Setup 6 (no UAC or VC++ runtime)",
      labelKo: "Windows 인스톨러 · Inno Setup 6 (UAC · VC++ 런타임 불필요)",
      noteEn: "Per-user install by default with optional Add to PATH and Desktop shortcut.",
      noteKo: "기본 사용자별 설치(관리자 권한 불필요), PATH 자동 등록 및 바로가기 선택을 지원합니다.",
      code: `# 1. Download & run tinbox-v0.5.0-x86_64-pc-windows-msvc-setup.exe
#    https://github.com/jaon13/tinbox/releases/latest
# 2. Fetch external signed Linux kernels (optional CUDA GPU-PV: tinbox gpu fetch-kernel)
powershell -ExecutionPolicy Bypass -File "$env:LOCALAPPDATA\\Programs\\Tinbox\\scripts\\setup-runtime.ps1"
# 3. Run your first container
tinbox run --rm alpine:latest -- echo "hello from tinbox"`
    },
    tinpack: {
      labelEn: "TinPack Self-Extracting Installer · selectable per-user / per-machine",
      labelKo: "TinPack 자체 압축 해제 인스톨러 · 사용자별/시스템 선택 설치",
      noteEn: "Built from packaging/tinpack/tinpack.toml alongside Inno Setup with SHA-256 verification in SHA256SUMS.",
      noteKo: "packaging/tinpack/tinpack.toml 기반으로 Inno Setup과 함께 빌드되며 SHA256SUMS로 무결성을 검증할 수 있습니다.",
      code: `# 1. Download & run tinbox-v0.5.0-x86_64-pc-windows-msvc-tinpack-setup.exe
#    https://github.com/jaon13/tinbox/releases/latest
# 2. Optional: enable CUDA GPU-PV broker (1 UAC prompt) & fetch dxgkrnl kernel
tinbox gpu fetch-kernel
tinbox gpu install-service
tinbox run --rm --gpu nvidia/cuda:12.6.0-base-ubuntu24.04 -- nvidia-smi`
    },
    winget: {
      labelEn: "WinGet (pending merge of PR #519958 · 11/11 checks passed)",
      labelKo: "WinGet (PR #519958 11/11 통과 · 모더레이터 머지 대기 중)",
      noteEn: "Once microsoft/winget-pkgs#519958 is merged, install and upgrade with one command.",
      noteKo: "microsoft/winget-pkgs#519958 머지 직후부터 아래 한 줄로 설치·업데이트할 수 있습니다.",
      code: `winget install jaon13.tinbox
tinbox kernel status
tinbox run --rm alpine:latest -- echo "hello from tinbox"`
    },
    cargo: {
      labelEn: "Cargo · crates.io (Rust stable toolchain)",
      labelKo: "Cargo · crates.io (Rust stable 필요)",
      noteEn: "Installs CLI/MCP/TUI (tinbox) and desktop GUI (tinbox-ui) directly from crates.io.",
      noteKo: "crates.io에서 CLI/MCP/TUI(tinbox)와 데스크톱 GUI(tinbox-ui)를 바로 설치합니다.",
      code: `cargo install tinbox
cargo install tinbox-ui
tinbox kernel fetch --manifest https://github.com/jaon13/tinbox-kernels/releases/download/kernels-v6.12.123-r2/kernels-manifest.json --profile openvmm
tinbox run --rm alpine:latest -- echo "hello from tinbox"`
    },
    zip: {
      labelEn: "Portable ZIP · x64 & Windows ARM64 Preview (experimental)",
      labelKo: "포터블 ZIP · x64 및 Windows ARM64 프리뷰 (실험적)",
      noteEn: "Includes tinbox.exe, tinbox-ui.exe, guest musl binaries, SKILL.md, and setup-runtime.ps1. ARM64 preview uses HCS UtilityVM fallback automatically when openvmm.exe is absent.",
      noteKo: "tinbox.exe, tinbox-ui.exe, 게스트 musl 바이너리, SKILL.md, setup-runtime.ps1 포함. ARM64 프리뷰는 openvmm.exe가 없을 때 HCS UtilityVM으로 자동 폴백됩니다.",
      code: `# x64:   tinbox-v0.5.0-x86_64-pc-windows-msvc.zip
# ARM64: tinbox-v0.5.0-aarch64-pc-windows-msvc.zip (experimental, hardware-unverified)
cd C:\\Tools\\tinbox
powershell -ExecutionPolicy Bypass -File .\\scripts\\setup-runtime.ps1
.\\tinbox.exe run --rm alpine:latest -- echo "hello from tinbox"
.\\tinbox-ui.exe --theme dark --lang en`
    }
  };

  const GALLERY_SHOTS = [
    { id: "containers", file: "gui_containers.png", tabKey: "gui.t.containers", capKey: "gui.c.containers" },
    { id: "images", file: "gui_images.png", tabKey: "gui.t.images", capKey: "gui.c.images" },
    { id: "compose", file: "gui_compose_split.png", tabKey: "gui.t.compose", capKey: "gui.c.compose" },
    { id: "network", file: "gui_network.png", tabKey: "gui.t.network", capKey: "gui.c.network" },
    { id: "snapshots", file: "gui_snapshots_palette.png", tabKey: "gui.t.snapshots", capKey: "gui.c.snapshots" },
    { id: "settings", file: "gui_settings.png", tabKey: "gui.t.settings", capKey: "gui.c.settings" }
  ];

  const MCP_CONFIGS = {
    antigravity: {
      label: "Antigravity (~/.gemini/antigravity/mcp_config.json)",
      code: `{
  "mcpServers": {
    "tinbox": {
      "command": "C:\\\\path\\\\to\\\\tinbox.exe",
      "args": ["mcp", "--engine-root", "C:\\\\path\\\\to\\\\tinbox"]
    }
  }
}`
    },
    cursor: {
      label: "Cursor (.cursor/mcp.json)",
      code: `{
  "mcpServers": {
    "tinbox": {
      "command": "C:\\\\path\\\\to\\\\tinbox.exe",
      "args": ["mcp", "--engine-root", "C:\\\\path\\\\to\\\\tinbox"]
    }
  }
}`
    },
    claude: {
      label: "Claude Desktop (%APPDATA%\\Claude\\claude_desktop_config.json)",
      code: `{
  "mcpServers": {
    "tinbox": {
      "command": "C:\\\\path\\\\to\\\\tinbox.exe",
      "args": ["mcp", "--engine-root", "C:\\\\path\\\\to\\\\tinbox"]
    }
  }
}`
    },
    claudecode: {
      label: "Claude Code (CLI)",
      code: `claude mcp add tinbox -- C:\\path\\to\\tinbox.exe mcp --engine-root C:\\path\\to\\tinbox`
    },
    vscode: {
      label: "VS Code (.vscode/mcp.json)",
      code: `{
  "servers": {
    "tinbox": {
      "type": "stdio",
      "command": "C:\\\\path\\\\to\\\\tinbox.exe",
      "args": ["mcp", "--engine-root", "C:\\\\path\\\\to\\\\tinbox"]
    }
  }
}`
    },
    codex: {
      label: "Codex CLI (~/.codex/config.toml)",
      code: `[mcp_servers.tinbox]
command = "C:\\\\path\\\\to\\\\tinbox.exe"
args = ["mcp", "--engine-root", "C:\\\\path\\\\to\\\\tinbox"]`
    }
  };

  const params = new URLSearchParams(window.location.search);
  const qLang = params.get("lang");
  const qTheme = params.get("theme");
  let lang = qLang === "ko" || qLang === "en"
    ? qLang
    : (localStorage.getItem("tinbox_site_lang") === "ko" ? "ko" : "en");
  let theme = qTheme === "light" || qTheme === "dark"
    ? qTheme
    : (localStorage.getItem("tinbox_site_theme") === "light" ? "light" : "dark");
  let activeShot = "images";
  let activeMcp = "antigravity";
  let activeDoc = "quick";
  let activeInstall = "exe";
  const VIDEO_IDS = { en: "TbDliL_o-EI", ko: "eE0p6ove6t8" };
  let demoPlaying = false;

  function resetDemoFacade() {
    const facade = document.getElementById("demo-facade");
    const stage = document.getElementById("demo-stage");
    const thumb = document.getElementById("demo-thumb");
    if (thumb) {
      thumb.src = `assets/thumb-${lang}.png`;
      thumb.alt = lang === "ko"
        ? "tinbox 24초 데모 영상 썸네일"
        : "tinbox launch demo thumbnail";
    }
    if (facade) {
      facade.setAttribute("aria-label", t("demo.play_aria"));
      facade.hidden = false;
    }
    if (stage) {
      stage.innerHTML = "";
      stage.hidden = true;
    }
    demoPlaying = false;
  }

  function playDemo() {
    const facade = document.getElementById("demo-facade");
    const stage = document.getElementById("demo-stage");
    if (!stage) return;
    const vid = VIDEO_IDS[lang] || VIDEO_IDS.en;
    const iframe = document.createElement("iframe");
    iframe.src = `https://www.youtube-nocookie.com/embed/${vid}?autoplay=1&rel=0&modestbranding=1`;
    iframe.title = lang === "ko" ? "tinbox 데모 영상" : "tinbox launch demo";
    iframe.allow = "accelerometer; autoplay; clipboard-write; encrypted-media; gyroscope; picture-in-picture; web-share";
    iframe.referrerPolicy = "strict-origin-when-cross-origin";
    iframe.allowFullscreen = true;
    stage.innerHTML = "";
    stage.appendChild(iframe);
    if (facade) facade.hidden = true;
    stage.hidden = false;
    demoPlaying = true;
  }

  function t(key) {
    return (I18N[lang] && I18N[lang][key]) || I18N.en[key] || key;
  }

  function applyTheme() {
    document.documentElement.dataset.theme = theme;
    const btn = document.getElementById("theme-toggle");
    if (btn) {
      btn.textContent = theme === "dark" ? "Light" : "Dark";
      btn.setAttribute("aria-label", theme === "dark" ? "Switch to light theme" : "Switch to dark theme");
    }
    const heroImg = document.getElementById("hero-shot");
    if (heroImg) {
      heroImg.src = `assets/screenshots/${theme}/gui_images.png`;
    }
    updateGalleryImage();
    localStorage.setItem("tinbox_site_theme", theme);
  }

  function applyLang() {
    document.documentElement.lang = lang;
    document.querySelectorAll("[data-i18n]").forEach((el) => {
      el.textContent = t(el.dataset.i18n);
    });
    const btn = document.getElementById("lang-toggle");
    if (btn) {
      btn.textContent = lang === "en" ? "KO" : "EN";
    }
    document.querySelectorAll("[data-shot-tab]").forEach((btnEl) => {
      const s = GALLERY_SHOTS.find((item) => item.id === btnEl.dataset.shotTab);
      if (s) btnEl.textContent = t(s.tabKey);
    });
    const wikiUrl = lang === "ko"
      ? "https://github.com/jaon13/tinbox/wiki/Home-ko"
      : "https://github.com/jaon13/tinbox/wiki";
    document.querySelectorAll("[data-wiki-link]").forEach((a) => {
      a.setAttribute("href", wikiUrl);
    });
    if (demoPlaying) {
      playDemo();
    } else {
      resetDemoFacade();
    }
    updateGalleryImage();
    updateInstallBox();
    localStorage.setItem("tinbox_site_lang", lang);
  }

  function updateGalleryImage() {
    const shot = GALLERY_SHOTS.find((s) => s.id === activeShot) || GALLERY_SHOTS[0];
    const img = document.getElementById("gallery-img");
    const cap = document.getElementById("gallery-cap");
    const fileTag = document.getElementById("gallery-file");
    if (img) img.src = `assets/screenshots/${theme}/${shot.file}`;
    if (img) img.alt = `tinbox-ui ${t(shot.tabKey)} (${theme})`;
    if (cap) cap.textContent = t(shot.capKey);
    if (fileTag) fileTag.textContent = `${theme}/${shot.file}`;
  }

  function updateInstallBox() {
    const m = INSTALL_METHODS[activeInstall] || INSTALL_METHODS.exe;
    const lbl = document.getElementById("inst-label");
    const code = document.getElementById("inst-code");
    const note = document.getElementById("inst-note");
    if (lbl) lbl.textContent = lang === "ko" ? m.labelKo : m.labelEn;
    if (code) code.textContent = m.code;
    if (note) note.textContent = lang === "ko" ? m.noteKo : m.noteEn;
  }

  function selectShot(id) {
    activeShot = id;
    document.querySelectorAll("[data-shot-tab]").forEach((b) => {
      b.classList.toggle("active", b.dataset.shotTab === id);
    });
    updateGalleryImage();
  }

  function selectMcp(id) {
    activeMcp = id;
    const cfg = MCP_CONFIGS[id] || MCP_CONFIGS.antigravity;
    document.querySelectorAll("[data-mcp-tab]").forEach((b) => {
      b.classList.toggle("active", b.dataset.mcpTab === id);
    });
    const label = document.getElementById("mcp-cfg-label");
    const code = document.getElementById("mcp-cfg-code");
    if (label) label.textContent = cfg.label;
    if (code) code.textContent = cfg.code;
  }

  function selectDoc(id) {
    activeDoc = id;
    document.querySelectorAll("[data-doc-tab]").forEach((b) => {
      b.classList.toggle("active", b.dataset.docTab === id);
    });
    document.querySelectorAll("[data-doc-panel]").forEach((p) => {
      p.hidden = p.dataset.docPanel !== id;
    });
  }

  function selectInstall(id) {
    activeInstall = id;
    document.querySelectorAll("[data-install-tab]").forEach((b) => {
      b.classList.toggle("active", b.dataset.installTab === id);
    });
    updateInstallBox();
  }

  function bindCopyButtons() {
    document.querySelectorAll("[data-copy-target]").forEach((btn) => {
      btn.addEventListener("click", async () => {
        const target = document.getElementById(btn.dataset.copyTarget);
        if (!target) return;
        const text = target.textContent || "";
        try {
          await navigator.clipboard.writeText(text);
        } catch {
          const ta = document.createElement("textarea");
          ta.value = text;
          document.body.appendChild(ta);
          ta.select();
          document.execCommand("copy");
          ta.remove();
        }
        const prev = btn.textContent;
        btn.textContent = lang === "ko" ? "복사됨" : "Copied";
        setTimeout(() => {
          btn.textContent = prev;
        }, 1200);
      });
    });
  }

  document.addEventListener("DOMContentLoaded", () => {
    const themeBtn = document.getElementById("theme-toggle");
    if (themeBtn) {
      themeBtn.addEventListener("click", () => {
        theme = theme === "dark" ? "light" : "dark";
        applyTheme();
      });
    }
    const langBtn = document.getElementById("lang-toggle");
    if (langBtn) {
      langBtn.addEventListener("click", () => {
        lang = lang === "en" ? "ko" : "en";
        applyLang();
      });
    }
    document.querySelectorAll("[data-shot-tab]").forEach((b) => {
      b.addEventListener("click", () => selectShot(b.dataset.shotTab));
    });
    document.querySelectorAll("[data-mcp-tab]").forEach((b) => {
      b.addEventListener("click", () => selectMcp(b.dataset.mcpTab));
    });
    document.querySelectorAll("[data-doc-tab]").forEach((b) => {
      b.addEventListener("click", () => selectDoc(b.dataset.docTab));
    });
    document.querySelectorAll("[data-install-tab]").forEach((b) => {
      b.addEventListener("click", () => selectInstall(b.dataset.installTab));
    });
    const demoFacade = document.getElementById("demo-facade");
    if (demoFacade) {
      demoFacade.addEventListener("click", playDemo);
    }
    const heroDemoBtn = document.getElementById("hero-demo-btn");
    if (heroDemoBtn) {
      heroDemoBtn.addEventListener("click", () => {
        const sec = document.getElementById("demo");
        if (sec) sec.scrollIntoView({ behavior: "smooth", block: "center" });
        playDemo();
      });
    }
    bindCopyButtons();
    selectShot(activeShot);
    selectMcp(activeMcp);
    selectDoc(activeDoc);
    selectInstall(activeInstall);
    applyTheme();
    applyLang();
  });
})();
