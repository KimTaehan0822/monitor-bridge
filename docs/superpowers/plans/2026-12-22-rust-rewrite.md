# Rust로 다시 만들기 (새 UI 포함) 구현 계획

> **에이전트 작업자에게:** 꼭 쓸 보조 스킬: superpowers:subagent-driven-development(추천) 또는 superpowers:executing-plans. 단계는 체크박스(`- [ ]`)로 표시합니다.

**목표:** C# 판 Monitor Bridge(v0.7.0)의 모든 기능을 Rust로 옮기고, 확정한 새 UI(Slint)로 화면을 만들어, 배포 zip 10MB 이하의 exe 하나로 바꿔 끼울 수 있게 합니다.

**구조:** `rust/` cargo 작업 공간에 크레이트 3개를 둡니다. `mb-core`(윈도우 없이 테스트되는 규칙: 설정, 메시지, 암호 연결, 배치, 라우터, 파일 규칙), `mb-win`(윈도우 기능 감싸기), `mb-app`(exe: 게임컴·송출컴 동작, Slint 화면, 트레이). 통신은 표준 스레드와 블로킹 소켓으로 합니다(tokio 안 씀, 크기와 단순함). **C# 코드가 동작의 기준입니다.** 각 작업은 정해진 C# 파일을 읽고 같은 동작을 옮기며, 그 파일의 C# 테스트를 Rust 테스트로 옮깁니다.

**기술:** Rust 1.100.1 stable MSVC, `slint` 1.19(`renderer-software`), `windows` 크레이트, RustCrypto(`aes-gcm`, `pbkdf2`, `hmac`, `sha2`), `serde`/`serde_json`, `png`, `getrandom`. 맞물림 시험용으로 .NET SDK 8.0.427(이미 설치됨).

**설계:** `docs/superpowers/specs/2026-12-22-rust-rewrite-design.md`(②), `docs/superpowers/specs/2026-12-22-ui-redesign-design.md`(①, 화면). 실행하는 사람은 두 문서를 모두 읽습니다.

## 전체 규칙
- 브랜치 `feat/rust-rewrite`. 끝나면 `main`에 `--ff-only`. 커밋: `git -c user.email=37567425+KimTaehan0822@users.noreply.github.com commit ...`, 메시지 끝에 `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.
- 윈도우 10 22H2 이상, 윈도우 11. 따로 설치할 실행 환경 없음(정적 CRT `-C target-feature=+crt-static`, `rust/.cargo/config.toml`).
- 배포 zip(exe + PDF 3개 + LICENSE.txt + THIRD-PARTY-NOTICES.txt) **10MB 이하**.
- 배포 프로필: `opt-level="z"`, `lto=true`, `codegen-units=1`, `strip=true`, `panic="abort"`. `#![windows_subsystem="windows"]`.
- Slint: `default-features=false`, `features=["std","compat-1-2","backend-winit","renderer-software","accessibility"]`.
- 화면에 보이는 모든 문구는 한국어. 문구는 C# 판의 같은 자리 문구를 그대로 씁니다(새 UI에서 새로 생긴 문구는 ① 문서 그대로).
- 예전 C# 판 v0.7.0과 연결: 메시지 바이트, 암호 연결, 설정 파일, 이름(뮤텍스, 작업, 통로, 레지스트리)이 C# 판과 똑같아야 합니다.
- 설정 파일에 새 키를 더하지 않습니다(③에서 정함). Rust가 저장한 `config.json`을 C# 판이 읽을 수 있어야 합니다.
- 게임컴에 창을 띄우는 동작은 C# 판에 있는 것만(설정, 전송, 붙여넣기 확인, 사용자가 열 때). 새로 만들지 않습니다.
- 커서를 숨기거나 입력을 가로채는 기능은 이 PC에서 자동 시험이나 혼자 확인 중에 켜지 않습니다. 해당 코드는 단위 시험(가짜 윈도우 함수)으로만 확인합니다.
- 기록 파일 `%AppData%\MonitorBridge\log.txt` 형식은 C# `Shared/Log.cs`와 같게.
- 모든 크레이트 테스트: `cd rust && cargo test --workspace`. 끝에 `test result: ok`가 크레이트 수만큼 나오면 통과.

## 점검할 곳 (테스트로 묶음)
1. **한글이 든 경로**(사용자 이름 `김태한`, 받는 폴더 `D:\녹화폴더\편집용`): 설정 읽기·쓰기, 작업 스케줄러 XML, 임시 폴더, 우클릭 메뉴 명령줄이 깨지지 않아야 합니다. → 작업 2, 9, 12의 테스트.
2. **한글·이모지 비밀번호**(`비밀번호🔒123`): C# 판과 같은 키가 나와 연결돼야 합니다. → 작업 4의 맞물림 테스트.
3. **파일 전송 중 상대가 꺼짐**: 전송은 실패로 끝나고, 눌린 키·버튼이 풀리고, 다시 연결되면 새 전송이 됩니다. → 작업 5, 7, 12의 테스트.
4. **송출컴이 커서를 숨긴 채 비정상 종료**: 다음 실행 때 맨 먼저 커서가 되돌아와야 합니다. → 작업 8, 15의 테스트.
5. **원격에 있을 때 모니터가 빠지거나 화면 배율이 섞임**(100%와 150%): 배치를 다시 읽고 커서가 게임컴으로 돌아오며, 좌표가 어긋나지 않아야 합니다. → 작업 6의 테스트.

---

## 파일 구조
```
rust/
  Cargo.toml                 작업 공간, 배포 프로필
  .cargo/config.toml         정적 CRT
  crates/mb-core/src/
    lib.rs
    log.rs                   기록 (Shared/Log.cs)
    config/{mod.rs,app_config.rs,hotkey.rs,hotkey_relay.rs}
    protocol/{mod.rs,messages.rs,codec.rs,wire.rs}   wire.rs = BinaryWriter 형식(7비트 길이 문자열 등)
    net/{mod.rs,secure_channel.rs,peer_connection.rs,auth_limiter.rs}
    layout/{mod.rs,monitor_info.rs,virtual_layout.rs}
    routing/input_router.rs
    files/{mod.rs,bundle.rs,receiver.rs,pacer.rs,progress.rs,tracker.rs,transfer.rs}
    clipboard_echo.rs
    uac/{prompt_gate.rs,command.rs}
    updates.rs               ReleaseVersion
    streamdeck.rs            BridgeState, PressParser
    peers.rs                 ③용 PC 목록 구조(지금은 1대)
  crates/mb-win/src/
    lib.rs
    dpapi.rs                 PasswordVault
    monitors.rs              MonitorEnumerator
    hooks.rs                 LowLevelHooks
    injector.rs              InputInjector, InputRoute
    cursor_hider.rs          CursorHider
    mouse_keys.rs            MouseKeysGuard
    clipboard.rs             글자·이미지(PNG)·파일 목록 읽기/쓰기, 변경 알림
    pipes/{mod.rs,streamdeck.rs,paste.rs,uac.rs}
    shell_menu.rs            ShellMenu
    autostart.rs             AutoStart (작업 스케줄러)
    uac_setup.rs             UacHelperSetup
    admin.rs                 AdminNotice
    streamdeck_install.rs    StreamDeckInstaller
    update_check.rs          WinHTTP로 최신 배포 확인
    tray.rs                  Shell_NotifyIcon, 알림, 아이콘 만들기(Icons)
    dark_title.rs            DwmSetWindowAttribute
  crates/mb-app/
    build.rs                 slint-build, 리소스(아이콘, 버전, 넣을 파일)
    ui/                      *.slint (theme.slint, widgets.slint, settings.slint, transfer.slint, paste_confirm.slint, tray_menu.slint, layout_canvas.slint)
    fonts/                   Pretendard-Regular.otf, Pretendard-Bold.otf, OFL.txt
    res/                     app.ico, monitor-bridge.streamDeckPlugin, MonitorBridge.UacHelper.exe (빌드 때 복사)
    src/{main.rs,args.rs,host.rs,receiver.rs,uac_link.rs,clipboard_sync.rs,tray_app.rs,settings_view.rs,windows_view.rs,render.rs}
  compat/CompatPeer/         C# 콘솔(net8.0), src/MonitorBridge.Core 참조. 맞물림 시험용
  scripts/size-check.ps1     배포 zip 만들고 크기 확인
```

---

### 작업 1: 작업 공간 뼈대와 기록

**파일:** 만들기 `rust/Cargo.toml`, `rust/.cargo/config.toml`, `rust/crates/{mb-core,mb-win,mb-app}/Cargo.toml`, `mb-core/src/{lib.rs,log.rs}`, `mb-app/src/main.rs`(빈 창 없이 끝나는 main), `rust/.gitignore`(`target/`).

**인터페이스:**
- 만듦: `mb_core::log::{info(msg: &str), error(msg: &str), set_path(path: PathBuf)}`. 기본 경로 `%AppData%\MonitorBridge\log.txt`. 줄 형식과 크기 제한은 `src/MonitorBridge/Shared/Log.cs`와 같게.

- [ ] **1단계: 실패하는 테스트 쓰기** — `log::tests::writes_line_with_level`: 임시 경로로 `set_path` 후 `info("a")`, `error("b")` → 파일에 두 줄, 각 줄이 `Log.cs`와 같은 머리(시각, 수준) 형식.
- [ ] **2단계:** `cargo test -p mb-core` → 실패(함수 없음).
- [ ] **3단계:** `log.rs` 구현. 여러 스레드에서 불러도 줄이 섞이지 않게 `Mutex`.
- [ ] **4단계:** `cargo test --workspace` 통과, `cargo build --release` 성공.
- [ ] **5단계: 커밋** `feat(rust): workspace skeleton and log`

### 작업 2: 설정 파일, 비밀번호 봉인, 단축키

**파일:** `mb-core/src/config/*`, `mb-win/src/dpapi.rs`, 테스트는 각 파일 안 `#[cfg(test)]`. 기준: `Config/AppConfig.cs`, `Config/Hotkey.cs`, `Config/HotkeyRelay.cs`, `Config/PasswordVault.cs`, 테스트 기준 `AppConfigTests.cs`, `HotkeyTests.cs`, `HotkeyRelayTests.cs`.

**인터페이스:**
- 만듦: `AppConfig`(필드는 C#과 같은 이름·기본값: `Role{Host,Receiver}`, `Password`, `ReceiverAddress`, `Port=24850`, `LockHotkey="Scroll"`, `QuickSwitchHotkey="Ctrl+Alt+Oem3"`, `FileSizeLimitMB=500`, `FileSpeedLimitMBps=30`, `AutoStart`, `Placements`, `HideReceiverCursor=true`, `StreamDeckPlugin`, `StartLocked`, `EnhancedSecurity`, `ENHANCED_MIN_PASSWORD=8`, 그 밖에 C# 파일에 있는 모든 필드), `serde(rename_all="PascalCase")`, enum은 문자열.
- `AppConfig::load(path: &Path, vault: &dyn Vault) -> AppConfig`, `AppConfig::save(&self, path: &Path, vault: &dyn Vault) -> io::Result<()>`, `AppConfig::password_unreadable(&self) -> bool`, `AppConfig::default_path() -> PathBuf`.
- `trait Vault { fn protect(&self, text: &str) -> String; fn try_unprotect(&self, sealed: &str) -> Option<String>; }`, `mb_win::dpapi::Dpapi`(설명 문자열 `"Monitor Bridge"`, `CRYPTPROTECT_UI_FORBIDDEN`, base64).
- `Hotkey { vk: i32, ctrl, alt, shift, win }`, `Hotkey::parse(&str) -> Option<Hotkey>`, `Hotkey::physical_keys() -> Vec<i32>`, `Hotkey::name_of(vk) -> Option<&str>`, `Display`, `HotkeyMatcher::{new, reset, on_key(vk, down) -> bool}`, `HotkeyRelay`(C# 파일 그대로).

- [ ] **1단계: 테스트 쓰기** — C# `AppConfigTests`, `HotkeyTests`, `HotkeyRelayTests`의 모든 경우를 옮김. 더해서:
  - `unknown_keys_are_kept`: C# 판이 모르는 키가 든 파일을 읽고 저장해도 그 키가 남는다(되돌리기 대비, `serde_json::Value`로 원본을 보관해 덮어쓰기).
  - `korean_path_roundtrip`: `…\김태한\MonitorBridge\config.json`에 저장·읽기.
  - `enhanced_saves_empty_password_and_sealed`: 저장 파일에 `"Password":""`와 `ProtectedPassword`.
  - `corrupt_file_moves_to_bak`: 깨진 JSON → `.bak`, 기본값.
- [ ] **2단계:** 실패 확인 `cargo test -p mb-core config`.
- [ ] **3단계:** 구현. 저장은 `.tmp`에 쓰고 바꾸기(C#과 같음). BOM 없는 UTF-8, `WriteIndented`와 같은 들여쓰기.
- [ ] **4단계:** 통과 확인. `mb-win`의 `Dpapi`는 `dpapi::tests::roundtrip`(봉인 → 열기 같음, 다른 문자열은 `None`).
- [ ] **5단계: 커밋** `feat(rust): config, DPAPI vault, hotkeys`

### 작업 3: 메시지 형식과 C# 맞물림 도구

**파일:** `mb-core/src/protocol/*`, 만들기 `rust/compat/CompatPeer/{CompatPeer.csproj,Program.cs}`, `mb-core/tests/compat_codec.rs`. 기준: `Protocol/MessageCodec.cs`, `Protocol/Messages.cs`, `Protocol/MouseButtonKind.cs`, 테스트 기준 `MessageCodecTests.cs`.

**인터페이스:**
- 만듦: `enum Message`(C# `Messages.cs`의 모든 종류, 번호 1~25와 `Unknown(u8)`), `MouseButtonKind`(C#과 같은 값), `type Guid16 = [u8; 16]`(C# `Guid.ToByteArray()` 바이트를 그대로, 해석하지 않음), `codec::encode(&Message) -> Vec<u8>`, `codec::decode(&[u8]) -> Result<Message, DecodeError>`.
- `wire.rs`: `.NET BinaryWriter`와 같은 쓰기·읽기: `bool`=1바이트, 정수·`f64` 리틀 엔디언, 문자열 = 7비트 가변 길이 + UTF-8, 바이트 배열 = `i32` 길이 + 내용. 읽기 검사(`ReadBytes` 길이, 모니터 수 0~64, 버튼 값 ≤ X2)는 C#과 같게.
- 만듦: `CompatPeer` 명령 `encode-samples` — C#으로 예시 메시지 전부(각 종류 하나씩, 한글 문자열 포함 `"녹화 2026.mkv"`, 127자·128자·16384자 문자열)를 인코딩해 한 줄에 `이름 16진수`로 출력. 명령 `config-read <path>` — C# `AppConfig.Load`로 읽어 모든 필드를 `이름=값` 줄로 출력(봉인된 비밀번호는 열렸는지만 `PasswordUnreadable=…`).

- [ ] **1단계: 테스트 쓰기** — `MessageCodecTests`의 경우 전부 + `unknown_type_decodes_to_unknown`(번호 200 → `Unknown(200)`, 오류 아님) + `truncated_is_error`. `tests/compat_codec.rs::matches_csharp_bytes`: `dotnet run --project ../compat/CompatPeer -- encode-samples` 결과의 모든 줄에 대해 Rust `encode`가 같은 바이트, `decode` 후 다시 `encode`도 같은 바이트. `dotnet`이 없으면 테스트를 건너뛰지 말고 실패(이 PC에는 있음). `tests/compat_config.rs::csharp_reads_rust_config`: 작업 2의 `AppConfig`로 모든 필드를 기본값이 아닌 값으로 저장(향상 보안 켬, 실제 DPAPI) → `CompatPeer config-read` 결과가 같은 값, `PasswordUnreadable=False`.
- [ ] **2단계:** 실패 확인.
- [ ] **3단계:** 구현.
- [ ] **4단계:** `cargo test -p mb-core --test compat_codec` 통과.
- [ ] **5단계: 커밋** `feat(rust): wire format matching the C# codec`

### 작업 4: 암호 연결

**파일:** `mb-core/src/net/secure_channel.rs`, `net/auth_limiter.rs`, `mb-core/tests/compat_channel.rs`, `CompatPeer` 명령 추가. 기준: `Net/SecureChannel.cs`, `Net/AuthLimiter.cs`, 테스트 기준 `SecureChannelTests.cs`, `EnhancedSecurityTests.cs`.

**인터페이스:**
- 만듦: `SecureChannel::connect(stream: TcpStream, password: &str, enhanced: bool) -> Result<SecureChannel, AuthError>`, `SecureChannel::accept(...)` 같은 모양, `send(&self, plaintext: &[u8]) -> io::Result<()>`(여러 스레드에서 부름, 내부 `Mutex`), `receive(&self) -> io::Result<Vec<u8>>`(한 스레드만), `shutdown(&self)`(다른 스레드의 `receive`를 깨움: `TcpStream::shutdown`). 보내기·받기 방향마다 AES 상태를 따로.
- `enum AuthError { WrongPassword, ModeMismatch { peer_enhanced: bool }, Dropped, Io(io::Error) }` — 문구는 C#과 같게(`"비밀번호가 맞지 않아요"` 등).
- 값(C# 그대로): Salt `"MonitorBridge-v1"`, PBKDF2-SHA256 100,000회 32바이트, 난수 16바이트 교환(먼저 쓰고 읽기), 세션 = HMAC(master, 클라이언트 난수‖서버 난수), 증명 HMAC(session, `client`/`server` 또는 `client-enhanced`/`server-enhanced`), 키 = HMAC(session, `enc`), 틀 = `[i32 LE 길이][nonce 12: 방향(클라 0, 서버 1), 0,0,0, u64 LE 카운터(1부터)][암호문][tag 16]`, 최대 1MB, 카운터가 줄거나 같으면 거부, 서버는 비밀번호가 맞으면 모드가 달라도 증명을 보내고 나서 거부. 고정 시간 비교.
- `AuthLimiter`: C# 파일 그대로(틀린 시도 횟수와 막는 시간).
- `CompatPeer` 명령 `serve <port> <password> [--enhanced]`(받은 메시지를 그대로 돌려보냄, `PeerConnection` 사용), `connect <host> <port> <password> [--enhanced]`(표준입력 16진수 줄을 보내고 받은 것을 출력).

- [ ] **1단계: 테스트 쓰기** — C# 두 테스트 파일의 경우 전부(같은 비밀번호 성공, 틀리면 `WrongPassword`, 모드 다르면 양쪽 `ModeMismatch` 방향 맞게, 재전송 거부, 방향 바이트 틀리면 거부, 1MB 넘으면 거부). `compat_channel.rs`: Rust 클라 ↔ C# `serve`, C# `connect` ↔ Rust 서버, 각각 비밀번호 `"pw"`와 `"비밀번호🔒123"`, 일반·향상 보안, 모드 불일치 양방향.
- [ ] **2~4단계:** 실패 확인 → 구현 → `cargo test -p mb-core secure_channel` 및 `--test compat_channel` 통과.
- [ ] **5단계: 커밋** `feat(rust): secure channel compatible with C#`

### 작업 5: 연결 유지와 큰 메시지 나누기

**파일:** `mb-core/src/net/peer_connection.rs`. 기준: `Net/PeerConnection.cs`, 테스트 기준 `PeerConnectionTests.cs`.

**인터페이스:**
- 소비: 작업 3 `codec`, 작업 4 `SecureChannel`.
- 만듦: `PeerConnection::new(ch: SecureChannel, ping: Duration /*2초*/, timeout: Duration /*6초*/) -> Arc<PeerConnection>`, `send(&self, m: Message) -> Result<(), SendError>`(막히지 않음, 64KB 넘으면 오류: 훅 콜백에서 부름), `send_bulk(&self, m: Message) -> Result<(), SendError>`(큐 16칸이 차면 기다림, 128MB 넘으면 오류, 순서 보장), `run(&self, on_message: impl FnMut(Message))`(쓰기·읽기·핑 스레드, 하나라도 끝나면 모두 끝내고 돌아옴), `close(&self)`, `is_closed(&self) -> bool`.
- 값: 틀 머리 바이트 0=통째, 1=조각, 2=마지막 조각, 조각 64KB, 입력(`send`)은 항상 큐에 있는 큰 데이터보다 먼저 나감, `Ping`·`Unknown`은 넘기지 않음, 받기 6초 없으면 끊음.

- [ ] **1단계: 테스트 쓰기** — `PeerConnectionTests` 전부 + `input_overtakes_bulk`(큰 메시지 3개를 큐에 넣은 뒤 `send(CursorMove)` → 받는 쪽에서 큰 메시지 마지막 조각보다 먼저 도착) + `peer_killed_mid_bulk_ends_run`(상대 소켓을 닫으면 `run`이 2초 안에 돌아오고 `send_bulk`가 오류).
- [ ] **2~4단계:** 실패 확인 → 구현(큐 두 개 + `Condvar` 하나, 쓰기 스레드가 높은 큐 먼저) → 통과.
- [ ] **5단계: 커밋** `feat(rust): peer connection with input priority`

### 작업 6: 모니터 배치와 입력 라우터

**파일:** `mb-core/src/layout/*`, `routing/input_router.rs`, `peers.rs`. 기준: `Layout/MonitorInfo.cs`, `Layout/VirtualLayout.cs`, `Routing/InputRouter.cs`, 테스트 기준 `VirtualLayoutTests.cs`, `InputRouterTests.cs`(427줄 전부).

**인터페이스:**
- 만듦: `MonitorInfo{pc_id, device_name, width, height, os_x, os_y, scale}` + `key()`(`"{pc_id}/{device_name}"`), `Placement{key, x, y}`, `VPoint{x, y}`, `PlacedMonitor`, `VirtualLayout::{new(monitors, placements), monitor_at, neighbor, move_by(from, dx, dy), to_os, from_os, snap, to_placements}`.
- `InputRouter`: C# 공개 기능을 같은 이름 규칙으로(`on_mouse_move`, `on_button`, `on_wheel`, `on_key`, `park_point`, `on_session_interrupted`, `resync`, `toggle_remote_lock`, `quick_switch`, `on_disconnected`, `on_layout_changed`, `active_pc_id`, `position`, `is_remote`, `remote_locked`), 결과 `RouterResult{block: bool, to_remote: Vec<Message>, local: Vec<LocalAction>}`, `LocalAction::{ParkAndHide, UnparkAndShow, Warp, ReleaseLocalKeys}`.
- `peers.rs`: `struct Peer { name: String, address: String }`, `struct Peers(Vec<Peer>)`, `Peers::from_config(&AppConfig) -> Peers`(지금은 `ReceiverAddress` 하나 → 이름 `"송출컴"` 한 개). 라우터의 "원격"은 지금처럼 하나.

- [ ] **1단계: 테스트 쓰기** — 두 C# 테스트 파일 전부 + `monitor_removed_while_remote_returns_home`(원격에서 그 PC 모니터를 뺀 배치로 `on_layout_changed` → 활성 PC가 게임컴, 원격으로 `CursorLeave`, 로컬 `UnparkAndShow`) + `mixed_scale_round_trip`(배율 1.0과 1.5 모니터에서 `to_os`→`from_os`가 같은 점).
- [ ] **2~4단계:** 실패 확인 → 구현 → `cargo test -p mb-core routing layout` 통과.
- [ ] **5단계: 커밋** `feat(rust): virtual layout and input router`

### 작업 7: 파일 규칙과 작은 규칙들

**파일:** `mb-core/src/files/*`, `clipboard_echo.rs`, `uac/*`, `updates.rs`, `streamdeck.rs`. 기준: `Files/*.cs`, `Shared/FileTransfer.cs`(윈도우와 상관없는 부분을 `files/transfer.rs`로), `Clipboard/ClipboardEcho.cs`, `Uac/*.cs`, `Updates/ReleaseVersion.cs`, `StreamDeck/BridgeState.cs`. 테스트 기준 `FileTransferTests.cs`, `FileReceiverMoveTests.cs`, `ClipboardFilesTests.cs`, `SpeedPacerTests.cs`, `TransferProgressTests.cs`, `TransferTrackerTests.cs`, `PromptGateTests.cs`, `UacCommandTests.cs`, `ReleaseVersionTests.cs`, `BridgeStateTests.cs`.

**인터페이스:**
- 만듦: `FileTransfer::new(limit_bytes: Box<dyn Fn()->u64>, peer_name: String, notify: Box<dyn Fn(&str)>, saved: Box<dyn Fn(Vec<PathBuf>, PathBuf)>, send: Box<dyn Fn(Message)>, send_bulk: Box<dyn Fn(Message)->io::Result<()>>, speed_mbps: Box<dyn Fn()->i32>, is_connected: Box<dyn Fn()->bool>)`, 메서드 `offer(&[PathBuf])`, `withdraw()`, `reannounce()`, `request(folder: &Path, offer_id: Guid16) -> RequestResult`, `cancel_all() -> bool`, `on_disconnected()`, `on_message(Message)`, `progress() -> Option<TransferProgress>`, `pending() -> Option<FileListOffer>`, `peer_limit_mb`, `peer_speed_mbps`. 값: 조각 60KB, 임시 루트 `%TEMP%\MonitorBridge`, 받는 중 폴더 `.MonitorBridge-받는중`, 보관 표시 `.keep`.
- `SpeedPacer`, `TransferProgress`(문구 `Describe`, `size`, `speed_text`, `tooltip` C#과 같은 한국어), `TransferTracker`, `FileBundle::plan`, `FileReceiver`(이름 겹침 `UniqueName` 규칙, 옮기기 재시도 300ms), `ClipboardEcho`, `UacCommand`(12바이트 `to_bytes`/`try_read`, C#과 같은 바이트), `PromptGate::is_active`, `ReleaseVersion::is_newer`, `BridgeState::to_json_line`(C#과 같은 JSON 키), `PressParser::parse_quick`.

- [ ] **1단계: 테스트 쓰기** — 위 C# 테스트 파일 전부 옮김 + `transfer_fails_when_peer_drops`(받는 중 `on_disconnected` → 상태 `Failed`, 임시 폴더 정리, 그 뒤 새 `request`는 `NotConnected`) + `korean_destination_folder`(`D:\녹화폴더\편집용` 대신 임시 폴더 아래 한글 폴더로 받기).
- [ ] **2~4단계:** 실패 확인 → 구현 → 통과.
- [ ] **5단계: 커밋** `feat(rust): file transfer rules and small cores`

### 작업 8: 윈도우 입력과 커서

**파일:** `mb-win/src/{monitors.rs,hooks.rs,injector.rs,cursor_hider.rs,mouse_keys.rs}`. 기준: `Shared/MonitorEnumerator.cs`, `Host/LowLevelHooks.cs`, `Receiver/InputInjector.cs`, `Receiver/InputRoute.cs`, `Receiver/IInputSink.cs`, `Shared/CursorHider.cs`, `Shared/MouseKeysGuard.cs`, `Native/Win32.cs`. 테스트 기준 `InputInjectorTests.cs`, `InputRouteTests.cs`, `MouseKeysGuardTests.cs`.

**인터페이스:**
- 만듦: `monitors::get(pc_id: &str) -> Vec<MonitorInfo>`(DPI 배율 포함, C#과 같은 `DeviceName`).
- `hooks::Hooks::install(on_mouse: Box<dyn FnMut(MouseEvent)->bool>, on_key: Box<dyn FnMut(KeyEvent)->bool>) -> Hooks`(돌려주는 `bool` = 막기), 전용 스레드와 메시지 루프, `invoke(&self, f: Box<dyn FnOnce()+Send>)`(훅 스레드에서 실행), 감시: 2초마다 훅이 살아 있는지 보고 다시 걸기(C# `CheckHooks`).
- `trait InputSink { fn move_to(x,y); fn button(MouseButtonKind, bool); fn wheel(bool, i32); fn key(scan: u16, ext: bool, down: bool, vk: u16); fn release_all(); }`, `injector::SendInputSink`, `InputRoute`(C# 그대로: UAC 창이 떠 있으면 UAC 통로로).
- `cursor_hider::{hide(), restore()}`: 숨길 때 시스템 커서를 투명 커서로, `restore`는 `SystemParametersInfoW(SPI_SETCURSORS)`. 
- `mouse_keys::MouseKeysGuard`(C# 그대로).
- 윈도우 함수는 `trait Win32Input`로 감싸 테스트에서 가짜로 바꿉니다(C# 테스트가 하던 방식).

- [ ] **1단계: 테스트 쓰기** — 세 C# 테스트 파일 전부(가짜 윈도우 함수) + `monitors::tests::lists_this_pc`(이 PC에서 1개 이상, 크기 > 0. 커서·입력을 건드리지 않음). 훅·숨기기는 이 PC에서 실제로 켜지 않습니다.
- [ ] **2~4단계:** 실패 확인 → 구현 → `cargo test -p mb-win` 통과.
- [ ] **5단계: 커밋** `feat(rust): windows input, hooks, cursor hiding`

### 작업 9: 윈도우 부가 기능

**파일:** `mb-win/src/{clipboard.rs,pipes/*,shell_menu.rs,autostart.rs,uac_setup.rs,admin.rs,streamdeck_install.rs,update_check.rs,dark_title.rs}`. 기준: `Shared/ClipboardSync.cs`의 윈도우 부분, `Shared/StreamDeckPipe.cs`, `UI/TrayContext.cs`의 `PasteChannel`, `Shared/ShellMenu.cs`, `Program.cs`의 `PasteArgs`, `UI/AutoStart.cs`, `Shared/UacHelperSetup.cs`, `Receiver/UacLink.cs`의 통로 부분, `Shared/AdminNotice.cs`, `Shared/StreamDeckInstaller.cs`, `Shared/UpdateCheck.cs`. 테스트 기준 `StreamDeckPipeTests.cs`, `ShellMenuTests.cs`, `AutoStartPathTests.cs`, `UacHelperSetupTests.cs`, `UacHelperResourceTests.cs`, `UacLinkTests.cs`, `AdminNoticeTests.cs`, `StreamDeckInstallerTests.cs`, `ClipboardFilesTests.cs`의 윈도우 부분.

**인터페이스:**
- 만듦: `clipboard::{read() -> Option<ClipContent>, write_text, write_png, write_files_offer, listen(hwnd)}`, `enum ClipContent { Text(String), Png(Vec<u8>), Files(Vec<PathBuf>) }`(이미지는 DIB → PNG, `png` 크레이트).
- `pipes::streamdeck::StreamDeckPipe::{new(name), publish(&BridgeState), on_press(cb)}`(이름·보안 설정·JSON 한 줄 C#과 같음), `pipes::paste::{PasteChannel::start(dir, cb), send(folder)}`, `pipes::uac::UacPipe`(이름 `MonitorBridge.Uac`, 소유자 SYSTEM 확인, 큐 1024, 다시 시작 3번).
- `shell_menu::{register(exe), unregister(), paste_args(args) -> Option<PathBuf>}`(레지스트리 위치·동사 이름·문구 `ShellMenu.Text` 그대로).
- `autostart::{is_enabled(), apply_elevated(on: bool) -> bool, task_exe_path() -> Option<PathBuf>}`(작업 이름 `MonitorBridge`, XML 내용 C#과 같게, 한글 경로는 작업 스케줄러 API로 읽기).
- `uac_setup::UacHelperSetup::{for_this_pc(), apply_elevated(on) -> bool, is_installed()}`(본체 안의 도우미 exe를 C#과 같은 위치에 풀고 같은 서비스 이름으로 등록).
- `admin::{is_elevated(), restart_elevated(args), wait_for_pid(args), take_over(...)}`, 문구 `TrayLine`, `RestartText` 그대로.
- `streamdeck_install::{install(bytes) , uninstall(), is_installed()}`(C# 동작 그대로, 스트림덱 앱을 일반 권한으로 다시 켬).
- `update_check::latest_tag() -> Option<String>`(WinHTTP, `https://api.github.com/repos/KimTaehan0822/monitor-bridge/releases/latest`, 사용자 에이전트는 `MonitorBridge/<버전>`).
- `dark_title::apply(hwnd, dark: bool)`(속성 20, 실패하면 19).

- [ ] **1단계: 테스트 쓰기** — 위 C# 테스트 파일 전부 + `autostart_xml_with_korean_path`(`C:\Users\김태한\…\MonitorBridge.exe`가 XML에 그대로) + `paste_args_korean_folder` + `streamdeck_pipe_rejects_other_user`(C# 테스트와 같은 확인). 레지스트리·작업 스케줄러를 실제로 바꾸는 테스트는 C# 테스트처럼 임시 키·가짜 실행기로.
- [ ] **2~4단계:** 실패 확인 → 구현 → `cargo test -p mb-win` 통과.
- [ ] **5단계: 커밋** `feat(rust): clipboard, pipes, shell menu, autostart, UAC setup, updates`

### 작업 10: 게임컴 동작

**파일:** `mb-app/src/host.rs`. 기준: `Host/HostService.cs`(394줄 전부).

**인터페이스:**
- 소비: `Hooks`, `InputRouter`, `VirtualLayout`, `PeerConnection`, `SecureChannel::connect`, `Peers`, `HotkeyMatcher`, `StreamDeckPipe`.
- 만듦: `HostService::new(cfg: Arc<AppConfig>, notify: Box<dyn Fn(&str)+Send+Sync>) -> HostService`, `start(&self, locked: bool)`, `stop(&self)`, `connection(&self) -> Option<Arc<PeerConnection>>`, 알림 `on_status(cb: Fn(HostStatus))`(`Disconnected`, `Connected`, `Locked`), `on_bridge_state(cb: Fn(BridgeState))`, `on_peer_build(cb: Fn(String))`. 연결 루프는 `Peers`의 각 항목마다 하나(지금은 하나). 다시 연결 간격, 3초 연결 제한, 10초 인증 제한, 알림 문구는 C# 그대로.

- [ ] **1단계: 테스트 쓰기** — 가짜 훅(`trait HookSource`)과 이 PC 안의 `ReceiverService`(작업 11) 또는 `CompatPeer serve`로: `connects_and_sends_hotkey_config`(연결 직후 `HotkeyConfig`, `Hello` 순서), `wrong_password_notifies_once`, `mode_mismatch_notifies_once`, `disconnect_returns_cursor_home`(연결이 끊기면 `on_disconnected` 결과대로 `UnparkAndShow`), `reconnects_after_peer_restart`.
- [ ] **2~4단계:** 실패 확인 → 구현 → 통과.
- [ ] **5단계: 커밋** `feat(rust): host service`

### 작업 11: 송출컴 동작

**파일:** `mb-app/src/{receiver.rs,uac_link.rs}`. 기준: `Receiver/ReceiverService.cs`, `Receiver/UacLink.cs`, `Shared/CursorHider.cs` 사용 방식, `UI/RippleWindow.cs`의 동작(그리기는 작업 14).

**인터페이스:**
- 만듦: `ReceiverService::new(cfg, notify, sink: Box<dyn InputSink>) -> ReceiverService`, `start() -> Result<(), String>`(포트를 못 열면 C# 문구 `"포트 {port}을(를) 열지 못했어요…"`), `stop()`, `connection()`, `on_bridge_state(cb)`, `on_highlight(cb)`, `request_hotkey(quick: bool)`(스트림덱 버튼 → `HotkeyRequest`). 연결마다 스레드, 향상 보안 잠금(`AuthLimiter`), 모드 불일치 알림 한 번. 예전 게임컴(`PeerState`를 안 보냄) 처리 C# 그대로.
- `UacLink::new(pipe_name, start_helper, trusted_owner, notify, retry) -> UacLink`(C# 그대로), `InputSink` 구현.

- [ ] **1단계: 테스트 쓰기** — `UacLinkTests` 전부 + `accepts_csharp_host`(`CompatPeer connect`로 붙어 `CursorMove`를 보내면 가짜 `InputSink`에 같은 좌표) + `blocked_ip_hangs_up`(향상 보안에서 틀린 비밀번호를 정해진 횟수 넘기면 바로 끊음) + `cursor_restored_on_stop`(가짜 숨기기 함수로 `stop` 때 `restore` 불림).
- [ ] **2~4단계:** 실패 확인 → 구현 → 통과.
- [ ] **5단계: 커밋** `feat(rust): receiver service and UAC link`

### 작업 12: 클립보드와 파일 연결

**파일:** `mb-app/src/clipboard_sync.rs`. 기준: `Shared/ClipboardSync.cs`, `UI/TrayContext.cs`의 붙여넣기·받기 알림 부분.

**인터페이스:**
- 소비: `mb_win::clipboard`, `FileTransfer`, `ClipboardEcho`, `PeerConnection`.
- 만듦: `ClipboardSync::new(conn: Box<dyn Fn()->Option<Arc<PeerConnection>>>, limit_bytes, speed_mbps, peer_name: &str, notify) -> ClipboardSync`(보이지 않는 메시지 창에서 클립보드 변경 받기, 파일 메시지는 별도 큐 스레드), `on_message(Message)`, `on_connected()`(`PeerSettings`, `PeerSpeed`, `Hello` 보내기, C#과 같은 순서), `progress()`, `cancel_all()`, `paste_into(folder)`, `on_saved(cb)`, `on_peer_build(cb)`, `peer_limit_mb()`, `peer_speed_mbps()`.

- [ ] **1단계: 테스트 쓰기** — 두 `ClipboardSync`를 이 PC 안에서 `PeerConnection`으로 이어(실제 클립보드 대신 `trait ClipboardPort` 가짜): `text_roundtrip`, `png_roundtrip`, `echo_not_resent`, `files_offer_request_and_save_korean_names`(`편집용 영상.mp4`), `peer_drop_mid_file_fails_and_next_works`, 그리고 C# 쪽과: `text_to_csharp`(`CompatPeer serve`가 돌려준 `ClipboardText`가 같은 문자열).
- [ ] **2~4단계:** 실패 확인 → 구현 → 통과.
- [ ] **5단계: 커밋** `feat(rust): clipboard and file sync`

### 작업 13: 화면 바탕과 설정 창

**파일:** `mb-app/ui/{theme.slint,widgets.slint,settings.slint,layout_canvas.slint}`, `mb-app/src/settings_view.rs`, `mb-app/fonts/*`, `mb-app/build.rs`. 기준: ① 문서 전체, 시안 `.superpowers/brainstorm/32-1797899329/content/ui-*.html`(먼저 `docs/superpowers/specs/ui-mockups/`로 복사해 커밋), `UI/SettingsForm.cs`(모든 항목, 검사, 경고 문구), `UI/LayoutCanvas.cs`(끌어 놓기, 붙임 `Snap`, 겹침 표시).

**인터페이스:**
- 만듦: `theme.slint`의 `global Theme`(① 문서 색표의 값 그대로, `dark: bool`), `widgets.slint`의 `Toggle`, `SettingRow`, `Segmented`, `NavItem`, `PcNode`, `ConnectionMap`, `PrimaryButton`, `SecondaryButton`, `HotkeyBox`("새 키를 누르세요 (Esc: 취소)"), `Details`("자세히" 펼침).
- `settings.slint`의 `SettingsWindow`: 메뉴 5개와 ① 문서 표의 항목 전부, 저장·취소, 저장 안 한 변경이 있으면 저장 버튼 강조, 테마는 고르면 바로 미리 보기·취소하면 되돌림, 늘 "연결" 메뉴에서 열림.
- `settings_view::show(cfg: &AppConfig, live: SettingsLive) -> Option<AppConfig>`(저장 누르면 새 설정, 취소면 `None`), `SettingsLive`는 C# `SettingsForm` 생성자가 받는 실시간 값들(상대 한도, 상대 속도, 관리자 상태, 전송 진행, 모니터 목록).
- 글꼴: Pretendard v1.3.9 `Regular`, `Bold`(`orioncactus/pretendard` 태그 `v1.3.9`의 `packages/pretendard/dist/public/static/`), OFL 라이선스 파일을 `fonts/OFL.txt`로. 고치지 않음.
- 창이 뜰 때 `dark_title::apply`.

- [ ] **1단계: 테스트 쓰기** — `settings_view::tests`(화면 없이 상태만): `save_applies_all_fields`, `cancel_changes_nothing`, `theme_preview_reverts_on_cancel`, `limits_validated_like_csharp`(C# `SettingsForm`의 최대 한도·최소 비밀번호 검사와 같은 경고), `receiver_hides_host_fields`.
- [ ] **2단계:** 실패 확인.
- [ ] **3단계:** 구현.
- [ ] **4단계:** 테스트 통과 + 화면 캡처 확인: `MonitorBridge.exe --render-settings <폴더>`(작업 15)가 메뉴 5개 × 테마 2개 × 역할 2개 PNG를 만듦. PNG를 직접 열어 시안과 비교(글자 잘림, 겹침, 대비).
- [ ] **5단계: 커밋** `feat(rust): theme, widgets and settings window`

### 작업 14: 작은 창, 트레이 아이콘, 새 트레이 메뉴

**파일:** `mb-app/ui/{transfer.slint,paste_confirm.slint,tray_menu.slint}`, `mb-app/src/{windows_view.rs,tray_app.rs}`, `mb-win/src/tray.rs`. 기준: ① 문서, `UI/TransferWindow.cs`, `UI/PasteConfirm.cs`, `UI/TrayContext.cs`(메뉴 항목, 문구, 아이콘 클릭 동작, 알림, 상태 문구), `UI/RippleWindow.cs`(물결 효과: 그대로 윈도우 레이어 창으로), `IconsTests.cs`.

**인터페이스:**
- 만듦: `tray::Tray::{new(icon), set_icon, set_tooltip, balloon(title, text), on_left_click(cb), on_right_click(cb)}`, `tray::icons::{connected(), locked(), disconnected()}`(C# `Icons.Make` 색과 자물쇠 그림, 가둠 `#C98A00`).
- `windows_view::{show_transfer(progress: Fn()->Option<TransferProgress>, cancel: Fn()->bool), ask_paste(peer: &str, offer: &FileListOffer, folder: &Path) -> bool, ripple_at(x, y)}`.
- `tray_app::TrayApp::run(cfg: AppConfig) -> !`: C# `TrayContext`의 역할 전체(역할에 따라 `HostService` 또는 `ReceiverService` 시작, `ClipboardSync`, 스트림덱 통로, 붙여넣기 통로, 상태 문구, 설정 저장 후 다시 시작, 끝내기). 트레이 메뉴는 오른쪽 클릭 때마다 Slint 창을 만들고 닫으면 버림(창이 없을 때 메모리 안 씀). 키보드 위아래·Enter·Esc, 바깥 클릭이면 닫힘.

- [ ] **1단계: 테스트 쓰기** — `IconsTests` 옮김 + `tray_app::tests::status_text_like_csharp`(세 상태의 툴팁 문구 C#과 같음) + `menu_items_enabled_like_csharp`(전송 중일 때만 취소 가능).
- [ ] **2단계:** 실패 확인.
- [ ] **3단계:** 구현.
- [ ] **4단계:** 테스트 통과 + `--render-transfer`, `--render-confirm`, `--render-tray-menu`, `--render-icon` PNG를 열어 확인(두 테마).
- [ ] **5단계: 커밋** `feat(rust): small windows, tray icon and tray menu`

### 작업 15: exe 조립과 명령줄

**파일:** `mb-app/src/{main.rs,args.rs,render.rs}`, `mb-app/build.rs`(버전, 아이콘, 넣을 파일), `streamdeck/scripts/release.mjs`(묶은 플러그인을 `rust/crates/mb-app/res/`에도 복사), `rust/scripts/size-check.ps1`. 기준: `Program.cs` 전체, `Shared/BuildInfo.cs`, `MonitorBridge.csproj`(버전, 넣는 리소스), `src/MonitorBridge.UacHelper`(빌드해서 `res/MonitorBridge.UacHelper.exe`로 복사하는 방법).

**인터페이스:**
- 만듦: `args::Command`(C# `Program.Main`의 모든 갈래: 붙여넣기 폴더 → 실행 중인 쪽에 넘기고 종료, `--selftest`, `--autostart on|off`, `--uac-helper on|off`, `--render-settings <폴더> [--receiver --same-limit --speed-guide --enhanced]`, `--render-confirm`, `--render-transfer`, `--render-icon`, `--render-ripple`, `--render-tray-menu`(새), `--preview-settings <config 경로>`(새: 서비스·훅·통로·뮤텍스를 하나도 쓰지 않고 그 설정 사본으로 설정 창만 띄움, 저장은 그 사본에만), 관리자 다시 시작 때 넘기는 값). 빌드 번호 형식 `x.y.z+yyyyMMdd.HHmm`(C# `InformationalVersion`과 같음).
- 순서: 붙여넣기 갈래 → **커서 되돌리기(`cursor_hider::restore`)** → 나머지 갈래 → 뮤텍스 `MonitorBridge.SingleInstance`(관리자 다시 시작이면 넘겨받기) → 이미 실행 중이면 C# 문구로 알림 → 패닉 때 커서 되돌리기 → `TrayApp::run`.

- [ ] **1단계: 테스트 쓰기** — `args::tests`(모든 갈래 해석) + `main_restores_cursor_first`(갈래 순서를 함수로 빼서 가짜로 확인) + `rust/scripts/size-check.ps1`: `cargo build --release` → 임시 폴더에 exe, PDF 3개(`docs/manual/*.pdf`), `LICENSE.txt`, `THIRD-PARTY-NOTICES.txt`(Rust 크레이트 라이선스 + Pretendard OFL + Slint 표시를 더해 갱신) → zip → 10,485,760바이트 이하가 아니면 실패.
- [ ] **2단계:** 실패 확인.
- [ ] **3단계:** 구현.
- [ ] **4단계:** `cargo test --workspace` 통과, `powershell -File rust/scripts/size-check.ps1` 출력 `OK <바이트>`.
- [ ] **5단계: 커밋** `feat(rust): assemble the exe`

### 작업 16: 이 PC 혼자 확인과 마지막 확인 목록

**파일:** 만들기 `docs/superpowers/plans/2026-12-22-rust-rewrite-checklist.md`. 바꾸기 `CLAUDE.md`(구조 표와 배포 순서를 Rust 기준으로: `cargo` 빌드, 버전 위치 `rust/crates/mb-app/Cargo.toml`, 크기 확인 스크립트), README 3개에 Slint 배지(배포 때 설명 갱신은 배포 순서에서).

- [ ] **1단계:** `cargo test --workspace`, `dotnet test`(C# 판도 여전히 통과), `size-check.ps1` 실행, 결과 숫자 기록.
- [ ] **2단계:** 이 PC 혼자 확인: Rust exe는 서비스를 시작하지 않는 실행만 씀(`--render-*`, `--preview-settings`). `--render-*` PNG 전부를 열어 보기(배율 100·125·150%는 `SLINT_SCALE_FACTOR`로), `--preview-settings`로 설정 창을 실제로 띄워 메모리 재기(30MB 안팎이면 통과, 넘으면 원인 적기), 지금 `config.json`을 임시 폴더에 복사해 `--preview-settings`로 열었을 때 화면에 같은 값이 나오는지. 실행 중인 C# Monitor Bridge와 작업 스케줄러는 건드리지 않음.
- [ ] **3단계:** 확인 목록 쓰기(두 PC가 필요한 것만, 항목마다 "어떻게 / 무엇이 보이면 통과"): 가장자리 넘기기 양방향, 가두기·빠른 전환 키와 스트림덱 버튼, 키보드·휠·버튼, 글자·이미지·파일 복사 양방향, 붙여넣기 확인, 전송 창·취소, 전송 중 랜선 뽑기, UAC 창(사용자가 막대를 올린 경우만), 자동 실행, 관리자 다시 시작, 섞어 쓰기(게임컴 Rust ↔ 송출컴 C#, 반대), 바꿔 끼운 뒤 설정 유지, 되돌리기(C# exe로 다시 덮어써도 설정 유지). 확인에 쓸 파일 전체 경로(exe, 백업 위치)를 맨 위 "파일 위치"에 하나씩.
- [ ] **4단계: 커밋** `docs: rust rewrite checklist and CLAUDE.md`
- [ ] **5단계:** 사용자에게 확인 목록과 파일 위치를 넘기고, 게임컴용 exe를 `monitor-bridge-share\new\`에 복사해 탐색기로 선택해 열기(사용자 규칙). 송출컴 바꿔 끼우기는 사용자가 "바꿔"라고 할 때만.
