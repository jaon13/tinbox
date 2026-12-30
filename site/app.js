(() => {
  "use strict";

  const I18N = {
    en: {
      "nav.features": "Features",
      "nav.benchmarks": "Benchmarks",
      "nav.gui": "Desktop UI",
      "nav.mcp": "MCP",
      "nav.docs": "Docs",
      "nav.security": "Security",
      "hero.badge": "v0.3.1 · Rust · WHPX + OpenVMM · MIT OR Apache-2.0",
      "hero.title": "Native Windows MicroVM Container Engine",
      "hero.sub": "Run OCI containers natively on Windows with a persistent Shared OpenVMM VM (12.88 GiB/s br0/veth, 139 MB for 5 containers), built-in MCP server for AI agents, and an OrbStack-style Rust desktop UI.",
      "hero.cta_quick": "Quickstart",
      "hero.cta_rel": "GitHub Releases",
      "hero.cta_mcp": "MCP Setup",
      "stat.1": "br0/veth Peak (64 MiB)",
      "stat.2": "Host RAM · 5 Containers",
      "stat.3": "Standard MCP Tools",
      "stat.4": "Permissive Dual License",
      "hero.frame_label": "tinbox-ui · Native egui/eframe Desktop GUI",
      "feat.kicker": "Architecture",
      "feat.title": "Shared OpenVMM VM by default. Full microVM isolation on demand.",
      "feat.desc": "One lightweight OpenVMM Linux VM handles everyday containers over Linux br0/veth networking, while --isolate launches a dedicated hypervisor sandbox per container.",
      "feat.c1.tag": "Default Mode",
      "feat.c1.title": "Persistent Shared VM",
      "feat.c1.body": "Managed by tinbox __vm-daemon with SingleInstanceGuard mutex protection, tinbox-guestd, br0/veth mesh, dynamic -p host forwarding, and automatic idle shutdown.",
      "feat.c2.tag": "Registry UX",
      "feat.c2.title": "Auto-Pull, Search & Local Auth",
      "feat.c2.body": "Built-in --pull missing|always|never, explicit docker.io / quay.io search, OCI v2 tag listing, and local ~/.tinbox/auth.json with read-only ~/.docker/config.json fallback.",
      "feat.c3.tag": "AI Native",
      "feat.c3.title": "Standard MCP stdio Server",
      "feat.c3.body": "Pure-Rust JSON-RPC 2.0 (2025-03-26 / 2024-11-05) exposing 14 annotated tools, 4 read-only resources, 4 workflow prompts, and a bundled SKILL.md for Antigravity, Cursor, Claude, VS Code, Windsurf, and Codex.",
      "feat.c4.tag": "Native UI",
      "feat.c4.title": "Desktop GUI + TUI",
      "feat.c4.body": "egui/eframe GUI with live Dark/Light/System themes, 5 auto-discovered languages, 4-tab searchable Settings, system tray, and a Lazydocker-style ratatui TUI.",
      "feat.c5.tag": "Compatibility",
      "feat.c5.title": "Docker CLI & Named Pipe API",
      "feat.c5.body": "Supports Compose stacks, volumes, multi-stage Dockerfile builds, restart policies, and Docker Engine API v1.45 over current-user SDDL Named Pipe.",
      "feat.c6.tag": "Compliance",
      "feat.c6.title": "Strict License Separation",
      "feat.c6.body": "Zero GPL crates in tinbox (enforced by cargo-deny). Linux kernels (GPL-2.0-only) are hosted externally with Ed25519 + SHA-256 verification.",
      "bench.kicker": "Benchmarks",
      "bench.title": "Idle Release Benchmarks vs WSL2",
      "bench.desc": "Measured on Windows 11 at idle CPU (3% → 12%) with target\\release\\tinbox.exe (Shared OpenVMM VM) compared against WSL2 kernel 6.18.58.1.",
      "bench.b1": "Container↔Container br0/veth (64 MiB × 10)",
      "bench.b2": "Container↔Container br0/veth (256 MiB × 10)",
      "bench.b3": "Host Dynamic -p Forward (64 MiB × 5)",
      "bench.b4": "br0/veth TCP RTT (P50, lower is better)",
      "bench.s1": "5 Containers Total Host RAM",
      "bench.s2": "exec echo (avg, 10×)",
      "bench.s3": "tinbox vm stop teardown",
      "bench.s4": "MCP tools/list overhead",
      "bench.foot": "Additional highlights: minimal WHPX cold boot 115.78 ms (P50) · CoW snapshot restore 22.86 ms (WHPX) / 33.30 ms (OpenVMM) · Parallel zlib-rs EROFS build 118.35 ms (redis:7-alpine).",
      "gui.kicker": "Desktop GUI",
      "gui.title": "OrbStack-style Native Windows Interface",
      "gui.desc": "Toggle the site Dark/Light theme in the top bar to switch all 6 live screenshots between real Dark and Light builds of tinbox-ui.exe.",
      "gui.t.containers": "Containers",
      "gui.t.images": "Images & Registry",
      "gui.t.compose": "Compose Stacks",
      "gui.t.network": "Network Topology",
      "gui.t.snapshots": "Snapshots & Palette",
      "gui.t.settings": "4-Tab Settings",
      "gui.c.containers": "Unified view across Shared VM and isolated microVMs with Info, live Stats, Logs, and Exec tabs.",
      "gui.c.images": "8 Quick Picks, explicit on-demand search (docker.io / quay.io), tag selector, and neutral monogram badges.",
      "gui.c.compose": "Split-pane Compose stack management with private mesh status and per-service controls.",
      "gui.c.network": "4-layer container-edge-dot port topology with hover pop-tips and optional read-only SSH remote Docker hosts.",
      "gui.c.snapshots": "Instant CoW VM snapshots paired with the Ctrl+K keyboard command palette.",
      "gui.c.settings": "4 clean tabs (General, Engine, Registry, Advanced), pinned all-tabs search, theme selector, and source transparency card.",
      "mcp.kicker": "AI Agent Control",
      "mcp.title": "Standard MCP stdio Server (tinbox mcp)",
      "mcp.desc": "Zero extra dependencies. Run tinbox mcp --print-config or copy the exact snippet for your client.",
      "mcp.tools_title": "14 Annotated Tools",
      "mcp.legend": "Green = readOnly · Blue = mutating · Amber = destructive",
      "mcp.res_title": "4 Read-Only Resources",
      "mcp.prompts_title": "4 Workflow Prompts & Agent Skill",
      "mcp.prompts_desc": "Built-in MCP prompts/list & prompts/get plus a portable SKILL.md teaching agents Shared VM defaults, non-destructive debugging, and safe cleanup.",
      "docs.kicker": "Documentation",
      "docs.title": "Get Started in Minutes",
      "docs.desc": "Essential guides right here on the landing page, linked to full Markdown manuals on GitHub.",
      "docs.t.quick": "Quickstart",
      "docs.t.cli": "CLI Reference",
      "docs.t.svm": "Shared VM",
      "docs.t.reg": "Registry Security",
      "docs.t.lic": "License & Signing",
      "sec.kicker": "Trust & Licensing",
      "sec.title": "Transparent, Direct, Permissively Licensed",
      "sec.c1.title": "Direct Registry HTTPS",
      "sec.c1.body": "Credentials live locally in ~/.tinbox/auth.json (plus read-only ~/.docker/config.json fallback). Zero proxy servers, zero telemetry, redacted Debug output.",
      "sec.c2.title": "SignPath Code Signing",
      "sec.c2.body": "Free Authenticode code signing application via SignPath Foundation (committers/approvers: jaon13). Transfers data only when explicitly requested.",
      "sec.c3.title": "External Kernel Boundary",
      "sec.c3.body": "tinbox and tinbox-ui are MIT OR Apache-2.0. External GPL-2.0-only Linux kernels are downloaded separately and verified with Ed25519 + SHA-256.",
      "foot.note": "MIT OR Apache-2.0 · No GPL-2.0-only Linux kernel binary is bundled in the tinbox repository."
    },
    ko: {
      "nav.features": "기능",
      "nav.benchmarks": "벤치마크",
      "nav.gui": "데스크톱 UI",
      "nav.mcp": "MCP",
      "nav.docs": "문서",
      "nav.security": "보안",
      "hero.badge": "v0.3.1 · Rust · WHPX + OpenVMM · MIT OR Apache-2.0",
      "hero.title": "네이티브 Windows MicroVM 컨테이너 엔진",
      "hero.sub": "상주형 Shared OpenVMM VM(br0/veth 12.88 GiB/s, 5컨테이너 139 MB RAM), AI 에이전트용 표준 MCP 서버, OrbStack 스타일의 Rust 데스크톱 UI를 하나의 경량 엔진으로 제공합니다.",
      "hero.cta_quick": "빠른 시작",
      "hero.cta_rel": "GitHub Releases",
      "hero.cta_mcp": "MCP 설정",
      "stat.1": "br0/veth 최고 (64 MiB)",
      "stat.2": "5컨테이너 총 호스트 RAM",
      "stat.3": "표준 MCP 도구",
      "stat.4": "이중 허용적 라이선스",
      "hero.frame_label": "tinbox-ui · 네이티브 egui/eframe 데스크톱 GUI",
      "feat.kicker": "아키텍처",
      "feat.title": "기본은 Shared OpenVMM VM, 필요 시 완전 격리 MicroVM.",
      "feat.desc": "일상 컨테이너는 단일 OpenVMM Linux VM의 br0/veth 브리지 위에서 가볍고 빠르게 실행하고, --isolate 플래그로 컨테이너별 독립 하이퍼바이저 격리를 선택할 수 있습니다.",
      "feat.c1.tag": "기본 모드",
      "feat.c1.title": "상주형 Shared VM",
      "feat.c1.body": "SingleInstanceGuard 뮤텍스로 보호되는 tinbox __vm-daemon과 tinbox-guestd가 br0/veth 메시, 동적 -p 포트 포워딩, 유휴 자동 종료를 관리합니다.",
      "feat.c2.tag": "레지스트리 UX",
      "feat.c2.title": "자동 Pull · 검색 · 로컬 인증",
      "feat.c2.body": "--pull missing|always|never, 명시적 docker.io / quay.io 검색, OCI v2 태그 목록, 로컬 ~/.tinbox/auth.json 및 읽기 전용 ~/.docker/config.json 폴백을 지원합니다.",
      "feat.c3.tag": "AI 네이티브",
      "feat.c3.title": "표준 MCP stdio 서버",
      "feat.c3.body": "외부 의존성 0의 순수 Rust JSON-RPC 2.0(2025-03-26 / 2024-11-05)으로 도구 14개, 읽기 전용 리소스 4개, 워크플로우 프롬프트 4개 및 번들 SKILL.md를 Antigravity, Cursor, Claude, VS Code, Codex 등에 제공합니다.",
      "feat.c4.tag": "네이티브 UI",
      "feat.c4.title": "데스크톱 GUI + TUI",
      "feat.c4.body": "라이브 다크/라이트/시스템 테마, 5개 언어 자동 감지, 검색 가능한 4탭 설정, 시스템 트레이, Lazydocker 스타일 ratatui TUI를 포함합니다.",
      "feat.c5.tag": "호환성",
      "feat.c5.title": "Docker CLI & Named Pipe API",
      "feat.c5.body": "Compose 스택, 볼륨, 멀티스테이지 Dockerfile 빌드, 재시작 정책, 현재 사용자 SDDL ACL이 적용된 Docker Engine API v1.45 파이프를 지원합니다.",
      "feat.c6.tag": "컴플라이언스",
      "feat.c6.title": "엄격한 라이선스 분리",
      "feat.c6.body": "tinbox 내 GPL 크레이트 0개(cargo-deny 검증). GPL-2.0-only Linux 커널은 외부 배포 후 Ed25519 + SHA-256으로 검증합니다.",
      "bench.kicker": "벤치마크",
      "bench.title": "유휴 상태 릴리스 벤치마크 (WSL2 비교)",
      "bench.desc": "Windows 11 유휴 CPU(3% → 12%) 환경에서 target\\release\\tinbox.exe(Shared OpenVMM VM)와 WSL2 커널 6.18.58.1을 직접 비교한 실측 수치입니다.",
      "bench.b1": "컨테이너 간 br0/veth (64 MiB × 10)",
      "bench.b2": "컨테이너 간 br0/veth (256 MiB × 10)",
      "bench.b3": "호스트 동적 -p 포워딩 (64 MiB × 5)",
      "bench.b4": "br0/veth TCP RTT (P50, 낮을수록 우수)",
      "bench.s1": "5컨테이너 총 호스트 RAM",
      "bench.s2": "exec echo (평균, 10회)",
      "bench.s3": "tinbox vm stop 종료",
      "bench.s4": "MCP tools/list 지연",
      "bench.foot": "추가 지표: 최소 WHPX 콜드 부트 115.78 ms (P50) · CoW 스냅샷 복원 22.86 ms (WHPX) / 33.30 ms (OpenVMM) · 병렬 zlib-rs EROFS 빌드 118.35 ms (redis:7-alpine).",
      "gui.kicker": "데스크톱 GUI",
      "gui.title": "OrbStack 스타일 네이티브 Windows 인터페이스",
      "gui.desc": "상단 다크/라이트 토글을 누르면 아래 6개 실제 tinbox-ui.exe 스크린샷이 실시간으로 다크/라이트 버전으로 전환됩니다.",
      "gui.t.containers": "컨테이너",
      "gui.t.images": "이미지 & 검색",
      "gui.t.compose": "Compose 스택",
      "gui.t.network": "네트워크 토폴로지",
      "gui.t.snapshots": "스냅샷 & 팔레트",
      "gui.t.settings": "4탭 설정",
      "gui.c.containers": "Shared VM과 격리 microVM을 통합 표시하며 Info, Stats, Logs, Exec 탭을 제공합니다.",
      "gui.c.images": "추천 8개 Quick Picks, 버튼 클릭 시에만 동작하는 레지스트리 검색, 태그 선택, 중립 모노그램 배지를 제공합니다.",
      "gui.c.compose": "프라이빗 메시 상태와 서비스별 제어를 지원하는 분할 화면 Compose 스택 관리 뷰입니다.",
      "gui.c.network": "컨테이너 외곽 점 기반 4계층 포트 토폴로지(호버 툴팁)와 읽기 전용 SSH 원격 Docker 호스트 조회를 지원합니다.",
      "gui.c.snapshots": "즉시 복원 CoW 스냅샷과 Ctrl+K 키보드 커맨드 팔레트를 함께 제공합니다.",
      "gui.c.settings": "4개 탭(일반·엔진·레지스트리·고급), 전체 검색, 테마 전환, 소스 투명성 보안 카드로 단순화했습니다.",
      "mcp.kicker": "AI 에이전트 제어",
      "mcp.title": "표준 MCP stdio 서버 (tinbox mcp)",
      "mcp.desc": "추가 의존성 없음. tinbox mcp --print-config를 실행하거나 아래 클라이언트별 설정을 복사해 바로 연결하세요.",
      "mcp.tools_title": "주석 포함 도구 14개",
      "mcp.legend": "초록 = 읽기 전용 · 파랑 = 상태 변경 · 주황 = 삭제/주의",
      "mcp.res_title": "읽기 전용 리소스 4개",
      "mcp.prompts_title": "워크플로우 프롬프트 4개 & Agent Skill",
      "mcp.prompts_desc": "내장 MCP prompts/list·get과 휴대용 SKILL.md로 Shared VM 기본값, 비파괴 디버깅, 안전한 정리 규칙을 에이전트에 제공합니다.",
      "docs.kicker": "문서",
      "docs.title": "몇 분 만에 바로 시작하기",
      "docs.desc": "핵심 가이드를 한 페이지에서 빠르게 확인하고, 상세 문서는 GitHub docs/에서 열람할 수 있습니다.",
      "docs.t.quick": "빠른 시작",
      "docs.t.cli": "CLI 요약",
      "docs.t.svm": "Shared VM",
      "docs.t.reg": "레지스트리 보안",
      "docs.t.lic": "라이선스 & 서명",
      "sec.kicker": "신뢰 & 라이선스",
      "sec.title": "투명한 직접 연결, 허용적 라이선스",
      "sec.c1.title": "레지스트리 직접 HTTPS 통신",
      "sec.c1.body": "자격증명은 로컬 ~/.tinbox/auth.json에만 저장되며 ~/.docker/config.json은 읽기 전용 폴백입니다. 중계 서버·텔레메트리 없음, Debug 로그 자동 마스킹.",
      "sec.c2.title": "SignPath 코드 서명",
      "sec.c2.body": "SignPath Foundation 무료 오픈소스 Authenticode 서명 신청 진행 중(커미터/승인자: jaon13). 사용자 요청 없이 외부 전송을 수행하지 않습니다.",
      "sec.c3.title": "외부 커널 경계",
      "sec.c3.body": "tinbox와 tinbox-ui는 MIT OR Apache-2.0입니다. GPL-2.0-only Linux 커널은 별도 배포하며 Ed25519 + SHA-256으로 검증합니다.",
      "foot.note": "MIT OR Apache-2.0 · GPL-2.0-only Linux 커널 바이너리는 tinbox 저장소에 포함되지 않습니다."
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

  let lang = localStorage.getItem("tinbox_site_lang") === "ko" ? "ko" : "en";
  let theme = localStorage.getItem("tinbox_site_theme") === "light" ? "light" : "dark";
  let activeShot = "images";
  let activeMcp = "antigravity";
  let activeDoc = "quick";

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
    updateGalleryImage();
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
    bindCopyButtons();
    selectShot(activeShot);
    selectMcp(activeMcp);
    selectDoc(activeDoc);
    applyTheme();
    applyLang();
  });
})();
