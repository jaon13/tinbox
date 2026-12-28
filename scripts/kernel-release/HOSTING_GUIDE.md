# 외부 Linux 커널 릴리스 호스팅 및 Ed25519 서명 운영 가이드

이 디렉터리는 MIT OR Apache-2.0 라이선스 `tinbox` 본체 저장소와 **`GPL-2.0-only` Linux 커널 바이너리**를 완전히 분리하여 외부 호스팅·서명·자동 검증 배포하기 위한 Stage 9 파이프라인입니다.

---

## 1. GPL-2.0-only 분리 아키텍처

```mermaid
flowchart LR
    KORG["cdn.kernel.org (linux-6.12.123.tar.xz)"] --> GHA["GitHub Actions (release-kernels.yml)"]
    GHA --> BIN["ELF64 커널 2종 (vmlinux-engine / vmlinux-openvmm)"]
    GHA --> MAN["kernels-manifest.json + SHA256SUMS"]
    SEC["Secret: KERNEL_SIGNING_PRIVATE_KEY"] --> SIG["Ed25519 서명 (kernels-manifest.json.sig)"]
    MAN --> SIG
    BIN --> REL["GitHub Release (외부 GPL-2.0-only 자산)"]
    MAN --> REL
    SIG --> REL
    REL --> CLI["tinbox kernel fetch (공개키 서명 + SHA-256 검증)"]
```

- **원칙**: Git 저장소에는 `vmlinux-*.elf` 바이너리를 **절대 커밋하지 않습니다**.
- MIT 저장소에는 빌드 설정(`engine.config`, `openvmm.config`), 매니페스트 스키마, 서명/검증 스크립트, 그리고 32바이트 공개키(hex)만 보관합니다.
- 모든 `vmlinux` 바이너리는 `cdn.kernel.org`의 검증된 소스 SHA-256으로부터 CI에서 재현 가능하게 빌드되어 GitHub Releases 자산으로만 배포됩니다.

---

## 2. 파일 구성

| 파일 | 역할 |
| --- | --- |
| [`sign_release.py`](sign_release.py) | 외부 의존성 없는 순수 표준 라이브러리(`hashlib.sha512`) RFC 8032 Ed25519 키 생성·매니페스트 생성·서명·검증·변조 자가테스트 CLI |
| [`build_kernel_release.ps1`](build_kernel_release.ps1) | Windows PowerShell 5.1용 재현 가능 릴리스 패키저 (ELF64 헤더·SHA-256 검증 + `SHA256SUMS` + 매니페스트 + 서명 생성) |
| [`release-kernels.yml`](release-kernels.yml) | 공개 커널 릴리스 저장소의 `.github/workflows/release-kernels.yml`로 즉시 투입 가능한 GitHub Actions 워크플로 템플릿 |
| `sample-release/` (원본 연구 아카이브) | 실제 빌드된 `vmlinux-engine.elf` 및 `vmlinux-openvmm.elf`로부터 생성된 샘플 매니페스트·서명·체크섬·개발 전용 키셋 (`sign_release.py`로 재생성 가능) |

---

## 3. `kernels-manifest.json` v1 스키마

```json
{
  "schema_version": 1,
  "release_tag": "kernels-v6.12.123-r1",
  "created_at_utc": "2026-12-28T00:00:00Z",
  "license": "GPL-2.0-only",
  "source_url": "https://cdn.kernel.org/pub/linux/kernel/v6.x/linux-6.12.123.tar.xz",
  "source_sha256": "392e4f76ff9c70efabf4dc6d35ed340934b8b8c58e1c02fe8e19c53d842d37d5",
  "kernels": {
    "whpx": {
      "filename": "vmlinux-engine.elf",
      "download_url": "https://github.com/jaon13/tinbox-kernels/releases/download/kernels-v6.12.123-r1/vmlinux-engine.elf",
      "size_bytes": 15363712,
      "sha256": "17d410fd51d9c9d8e4e671838de3156628f6e841521e8cee352b6230f8fc043e",
      "config_sha256": "97ee01c1fe5f283687287c1f3e5d05fa3568bf12642d22e2ee6b0993829aee98"
    },
    "openvmm": {
      "filename": "vmlinux-openvmm.elf",
      "download_url": "https://github.com/jaon13/tinbox-kernels/releases/download/kernels-v6.12.123-r1/vmlinux-openvmm.elf",
      "size_bytes": 18102416,
      "sha256": "543375ab1bb5c34b9e04ed26af924acd69de667de14a04b72c615c641f2b1e5c",
      "config_sha256": "bc9659179a1fd0be56a5c920f3c0d74163667a8620ef2e0e7830a3ee8d791516"
    }
  }
}
```

### Wave 2 (`tinbox kernel fetch`) 연동 규약
- **서명 대상 바이트**: `kernels-manifest.json`의 정확한 원본 UTF-8(무BOM, LF 개행) 바이트 전체. JSON을 파싱 후 재직렬화해 검증하면 안 됩니다.
- **서명 포맷** (`kernels-manifest.json.sig`): raw 64바이트 Ed25519 서명을 소문자 128자리 hex 문자열(끝 개행 허용)로 저장합니다.
- **공개키 포맷** (`release-public-key.hex`): raw 32바이트 Ed25519 공개키를 소문자 64자리 hex 문자열(끝 개행 허용)로 저장합니다.
- **다운로드 URL 오버라이드**: 로컬 테스트 서버(`http://127.0.0.1:<port>/`)에서 검증할 때는 `build_kernel_release.ps1 -BaseUrl http://127.0.0.1:<port>`로 매니페스트를 생성하거나, 매니페스트 내 `filename`을 기준으로 베이스 URL에서 다운로드하면 됩니다.

---

## 4. Ed25519 신뢰 모델 및 검증 절차

1. **키 생성**: 오프라인 보안 환경에서 `sign_release.py --keygen`으로 32바이트 시드(`priv`)와 32바이트 공개키(`pub`)를 생성합니다.
2. **엄격 검증**: `ed25519_verify()`는 다음 조건을 강제합니다.
   - `S < L` (비정규 고차 스칼라 거부)
   - 공개키 `A` 및 서명 `R`의 유효한 Edwards 곡선 디코딩 확인
   - `[S]B == R + [k]A` 검증
3. **자가 테스트**:
   ```powershell
   python sign_release.py --tamper-selftest
   ```
   RFC 8032 §7.1 테스트 벡터 #1·#2, 정상 서명 통과, 서명 1비트 변조 거부(R/S 각각), 매니페스트 1비트 변조 거부, 오키 거부, 비정규 `S >= L` 거부를 모두 확인합니다.

> [!CAUTION]
> `sample-release/dev-only-key.priv`는 로컬 개발/단위 테스트 전용 키입니다. **운영 환경(프로덕션 릴리스)에서는 절대 사용하지 마세요.**

---

## 5. 키 로테이션(Key Rotation) 절차

1. **신규 키 생성**: 오프라인 환경에서 새 Ed25519 키셋(`key-v2`)을 생성합니다.
2. **이중 신뢰 유예 기간**: `tinbox` 클라이언트의 신뢰 공개키 목록에 `active`(기존 `key-v1`)와 `next`(신규 `key-v2`)를 동시에 포함해 마이너 버전을 먼저 배포합니다.
3. **CI 비밀키 교체**: GitHub 저장소 Secret `KERNEL_SIGNING_PRIVATE_KEY`를 `key-v2` 시드로 교체하고 새 태그(`kernels-v6.12.123-r2`)로 릴리스를 발행·검증합니다.
4. **구키 폐기**: 사용자가 업그레이드할 유예 기간(권장 1~2 릴리스 주기)이 지난 후 `key-v1` 공개키를 신뢰 목록에서 제거합니다.
5. **유출 시 즉시 대응**: 즉시 새 키로 전환하고, 해당 릴리스 태그를 철회·재서명하며 클라이언트에 긴급 키 폐기 패치를 배포합니다.

---

## 6. GitHub Releases 원스텝 배포 방법

1. 공개 저장소(예: `jaon13/tinbox-kernels`)를 생성하고 아래 파일만 배치합니다.
   - `configs/engine.config`
   - `configs/openvmm.config`
   - `scripts/sign_release.py`
   - `.github/workflows/release-kernels.yml` (이 디렉터리의 `release-kernels.yml` 복사)
2. 저장소 **Settings → Secrets and variables → Actions**에 `KERNEL_SIGNING_PRIVATE_KEY`(64자리 소문자 hex 시드)를 등록합니다.
3. 배포 실행:
   - 태그 푸시: `git tag kernels-v6.12.123-r1 && git push origin kernels-v6.12.123-r1`
   - 또는 **Actions → Release Signed Kernels → Run workflow** 수동 실행
4. 완료 후 생성된 GitHub Release에는 다음 8개 파일이 첨부됩니다: `vmlinux-engine.elf`, `engine.config`, `vmlinux-openvmm.elf`, `openvmm.config`, `SHA256SUMS`, `kernels-manifest.json`, `kernels-manifest.json.sig`, `release-public-key.hex`.
5. 클라이언트에는 `release-public-key.hex` 값만 배포(핀닝)하면 이후 모든 커널 다운로드가 서명 및 SHA-256으로 자동 검증됩니다.
