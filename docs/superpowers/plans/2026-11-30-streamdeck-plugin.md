# 스트림덱 플러그인 구현 계획

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**목표:** 설정에서 켜고 끄는 스트림덱 플러그인을 만든다. 가두기와 빠른 전환 두 버튼이 있고, 버튼에 가두기 상태와 마우스가 있는 PC가 보인다.

**구조:** Monitor Bridge가 이름 있는 파이프 `\\.\pipe\MonitorBridge.StreamDeck`를 열고 줄 단위 JSON으로 상태를 보낸다. 누름 신호도 같은 파이프로 받는다. 게임컴이 상태의 주인이고, 새 메시지 `PeerState`(종류 25)로 송출컴에 알린다. 플러그인(Node)은 `.streamDeckPlugin` 파일로 묶어 exe에 포함 리소스로 넣고, 설정 체크박스로 풀거나 지운다.

**기술:** C# .NET 8 WinForms, xunit. 플러그인은 Node 20, `@elgato/streamdeck` 3.0.4, rollup, TypeScript, `node --test`로 `streamdeck-obs-browser-click`과 같은 구성이다.

**설계 문서:** `docs/superpowers/specs/2026-11-30-streamdeck-plugin-design.md`

## 전역 제약
- 파이프 이름은 `MonitorBridge.StreamDeck`이다. 현재 사용자 SID에만 ReadWrite를 주고, NETWORK SID(`S-1-5-2`)는 거부한다. `PipeOptions.CurrentUserOnly`는 쓰지 않는다 (관리자 권한 토큰의 소유자가 Administrators라서 일반 권한 플러그인이 막힌다).
- 상태 JSON: `{"connected":bool,"locked":bool,"active":"game"|"stream"}`. 누름 JSON: `{"press":"lock"}` 또는 `{"press":"quick"}`. 한 줄에 하나씩, `\n`으로 끝난다.
- 플러그인 UUID는 `com.haeunga0822.monitor-bridge`이고, 동작 UUID는 `com.haeunga0822.monitor-bridge.lock`과 `com.haeunga0822.monitor-bridge.quick`이다.
- 설치 폴더: `%APPDATA%\Elgato\StreamDeck\Plugins\com.haeunga0822.monitor-bridge.sdPlugin`. 이 폴더 말고는 지우지 않는다.
- 플러그인 manifest 버전은 csproj `<Version>`에 `.0`을 붙인 값이다 (`0.5.0` → `0.5.0.0`).
- 스트림덱 앱은 원래 켜져 있었을 때만 다시 시작하고, 반드시 일반 권한으로 띄운다 (`explorer.exe "<StreamDeck.exe 경로>"`).
- 화면 문구는 한국어로 쓴다. 체크박스 문구는 "스트림덱 플러그인 설치"이고, 안내 문구는 "스트림덱 앱에서 ‘Monitor Bridge’ 버튼을 끌어다 놓으면 돼요."이다. 스트림덱이 없을 때는 "스트림덱 앱이 없어요"를 보여 준다.
- 빠른 전환 버튼 제목은 "게임컴" 또는 "송출컴"이다. 연결이 없으면 제목을 비운다.
- 커밋 작성자 메일은 `37567425+KimTaehan0822@users.noreply.github.com`이다.

## 설계와 다른 점
- 버튼 그림은 PNG 대신 SVG로 한다. 참고 플러그인(`obs-browser-click`)이 SVG로 잘 동작하고 있고, 크기별 그림이 필요 없기 때문이다. 스트림덱이 SVG를 흐리게 그리면 PNG로 바꾼다.
- 파이프 서버는 역할(게임컴/송출컴)이 바뀌어도 끊기지 않도록 TrayContext가 앱이 살아 있는 동안 하나만 둔다.

## 검토 중점
1. 스트림덱이 플러그인을 다시 띄우는 동안 파이프 접속이 두 개 겹쳐도, 새 접속에 바로 현재 상태가 와야 한다.
2. 송출컴이 예전 버전 게임컴(종류 25를 안 보냄)과 연결되면, 버튼은 "연결됨, 꺼짐, 게임컴"으로 보이고 누르면 동작해야 한다.
3. 플러그인 연결이 끊긴 뒤 `Publish`가 호출돼도 예외 없이 그 접속만 정리돼야 한다. 후크 스레드에서 막히면 안 된다.
4. 설정을 저장할 때 체크박스만 바꾸면 게임컴 연결이 끊기면 안 된다 (`SameConnection` 경로로 처리).
5. 압축 파일 안의 항목 경로가 설치 폴더 밖을 가리키면 풀지 않아야 한다.

---

### 작업 1: `PeerState` 메시지 (종류 25)

**파일:**
- 수정: `src/MonitorBridge.Core/Protocol/Messages.cs`, `src/MonitorBridge.Core/Protocol/MessageCodec.cs`
- 테스트: `tests/MonitorBridge.Core.Tests/MessageCodecTests.cs`

**인터페이스:**
- 만드는 것: `public sealed record PeerState(bool Locked, bool Remote) : Message;`. 쓸 때는 종류 바이트 25 다음에 `Locked`, `Remote`를 Boolean으로 쓴다.

- [ ] **1단계: 실패하는 테스트.** 기존 왕복 테스트 형식대로 `PeerState(true, false)`와 `PeerState(false, true)`를 쓰고 읽으면 같은 값이 나오는지 확인한다.
- [ ] **2단계:** `dotnet test --filter MessageCodec`를 실행하면 컴파일 오류로 실패한다.
- [ ] **3단계:** 레코드와 코덱의 두 줄(쓰기 `case`, 읽기 `25 =>`)을 추가한다.
- [ ] **4단계:** 같은 명령을 실행하면 통과한다.
- [ ] **5단계:** 커밋 `feat: PeerState message carries the game PC's lock and active PC`

### 작업 2: 상태와 누름 JSON (`BridgeState`)

**파일:**
- 생성: `src/MonitorBridge.Core/StreamDeck/BridgeState.cs`
- 테스트: `tests/MonitorBridge.Core.Tests/BridgeStateTests.cs`

**인터페이스:**
- 만드는 것:
  - `public sealed record BridgeState(bool Connected, bool Locked, bool Remote)`
  - `public static readonly BridgeState Offline = new(false, false, false);`
  - `public string ToJsonLine()`는 `{"connected":true,"locked":false,"active":"game"}\n`을 만든다. `System.Text.Json`을 쓰고 키 순서는 이대로 한다.
  - `public static class PressParser { public static bool? ParseQuick(string line) }`: `"quick"`이면 true, `"lock"`이면 false를 돌려준다. 그 밖의 값이나 잘못된 JSON이면 null을 돌려주고 예외는 던지지 않는다.

- [ ] **1단계: 테스트**
  - `ToJsonLine_Game`: `new BridgeState(true,false,false).ToJsonLine() == "{\"connected\":true,\"locked\":false,\"active\":\"game\"}\n"`
  - `ToJsonLine_StreamLocked`: `active`가 `"stream"`, `locked`가 true인지 확인한다.
  - `Parse`: `{"press":"quick"}`은 true, `{"press":"lock"}`은 false이다. `{"press":"x"}`, `not json`, `""`, `{"other":1}`은 모두 null이다.
- [ ] **2단계:** `dotnet test --filter BridgeState`를 실행하면 실패한다.
- [ ] **3단계:** 구현한다.
- [ ] **4단계:** 통과하는지 확인한다.
- [ ] **5단계:** 커밋 `feat: JSON lines for the Stream Deck plugin`

### 작업 3: 파이프 서버 (`StreamDeckPipe`)

**파일:**
- 생성: `src/MonitorBridge/Shared/StreamDeckPipe.cs`
- 테스트: `tests/MonitorBridge.Core.Tests/StreamDeckPipeTests.cs`

**인터페이스:**
- 사용하는 것: 작업 2의 `BridgeState`, `PressParser`.
- 만드는 것: `internal sealed class StreamDeckPipe : IDisposable`
  - `public const string DefaultName = "MonitorBridge.StreamDeck";`
  - `public StreamDeckPipe(string name)`, `public void Start()`
  - `public void Publish(BridgeState s)`: 마지막 상태를 기억하고, 접속한 모든 클라이언트에 보낸다. 쓰기가 실패한 클라이언트는 닫고 목록에서 뺀다. 호출한 스레드를 막지 않는다 (클라이언트마다 쓰기 큐를 두거나 `Task.Run`으로 쓴다).
  - `public event Action<bool>? Pressed`: 인자가 true면 빠른 전환이다.
- 동작:
  - `NamedPipeServerStreamAcl.Create(..., PipeDirection.InOut, NamedPipeServerStream.MaxAllowedServerInstances, PipeTransmissionMode.Byte, PipeOptions.Asynchronous, 0, 0, security)`로 받는 루프를 돈다.
  - 접속하면 마지막 상태를 바로 한 번 보낸다. 아직 없으면 `Offline`을 보낸다.
  - 읽기는 줄 단위로 하고, `PressParser`가 null이 아닐 때만 `Pressed`를 올린다.
  - 예외는 `Log.Error`로 남기고 루프는 계속 돈다.

- [ ] **1단계: 테스트.** 시험마다 고유한 파이프 이름(`"mb-test-" + Guid`)을 쓴다.
  - `SendsLastStateOnConnect`: `Publish(new(true,true,true))` 다음에 `NamedPipeClientStream`으로 접속하면 첫 줄에 `"locked":true`와 `"active":"stream"`이 있다.
  - `SendsOfflineBeforeAnyPublish`: 첫 줄에 `"connected":false`가 있다.
  - `TwoClientsBothGetUpdates`: 두 클라이언트가 접속한 뒤 `Publish`하면 둘 다 새 줄을 받는다.
  - `PressRaisesEvent`: 클라이언트가 `{"press":"quick"}\n`을 쓰면 `Pressed(true)`가 온다. 5초 안에 `TaskCompletionSource`로 확인한다.
  - `ClosedClientDoesNotBreakPublish`: 클라이언트를 닫은 뒤 `Publish`해도 예외가 없고, 그 뒤에 접속한 새 클라이언트는 상태를 받는다.
- [ ] **2단계:** `dotnet test --filter StreamDeckPipe`를 실행하면 실패한다.
- [ ] **3단계:** 구현한다. 보안 설정은 전역 제약을 따른다.
- [ ] **4단계:** 통과하는지 확인한다.
- [ ] **5단계:** 커밋 `feat: local named pipe for the Stream Deck plugin`

### 작업 4: 게임컴과 송출컴 연결

**파일:**
- 수정: `src/MonitorBridge/Host/HostService.cs`, `src/MonitorBridge/Receiver/ReceiverService.cs`, `src/MonitorBridge/UI/TrayContext.cs`

**인터페이스:**
- 사용하는 것: 작업 1의 `PeerState`, 작업 2의 `BridgeState`, 작업 3의 `StreamDeckPipe`.
- 만드는 것 (두 서비스 공통):
  - `public event Action<BridgeState>? BridgeStateChanged;`
  - `public void PressFromStreamDeck(bool quick)`

**동작:**
- **HostService**
  - `void PublishState()`는 후크 스레드에서만 부른다.
  - 상태는 `new BridgeState(_conn is not null, _locked || _router.RemoteLocked, _router.IsRemote)`로 만든다.
  - `_lastState`와 다를 때만 `BridgeStateChanged`를 올리고, 연결되어 있으면 `PeerState(Locked, Remote)`를 보낸다.
  - 호출하는 곳은 `Execute` 끝(`_remoteLockShown` 확인 옆), `Lock()`, `Unlock()`, 연결 직후(`_lastState = null` 다음), 끊긴 직후이다. 연결과 끊김은 `_hooks.Invoke(PublishState)`로 부른다.
  - `PressFromStreamDeck(q)`는 `_hooks.Invoke(() => OnHotkeyRequest(q))`이다.
- **ReceiverService**
  - 연결 직후 `BridgeState(true,false,false)`를 올린다 (예전 게임컴 대비).
  - `case PeerState ps`가 오면 `BridgeState(true, ps.Locked, ps.Remote)`를 올린다.
  - 끊기면 `BridgeState.Offline`을 올린다.
  - `PressFromStreamDeck(q)`는 `_conn`이 있을 때 `HotkeyRequest(q)`를 보낸다.
- **TrayContext**
  - 앱이 살아 있는 동안 `StreamDeckPipe` 하나를 둔다. 생성자에서 `Start()`하고, 종료할 때 `Dispose()`한다.
  - `StartServices`에서 `BridgeStateChanged += _pipe.Publish`를 연결하고, `_pipe.Pressed += q => (_host?.PressFromStreamDeck ?? _receiver?.PressFromStreamDeck)?.Invoke(q)`를 연결한다.
  - `StopServices`에서 `_pipe.Publish(BridgeState.Offline)`를 보낸다.

- [ ] **1단계:** 위 내용을 구현한다. 스레드와 후크가 얽혀 있어서 단위 테스트 대신 작업 7의 실제 장치 확인으로 증명한다.
- [ ] **2단계:** `dotnet build`가 경고 없이 성공하고, `dotnet test`는 전부 통과한다 (기존 221개와 새 테스트).
- [ ] **3단계:** 커밋 `feat: game PC shares lock and active PC; Stream Deck presses act like the hotkeys`

### 작업 5: 플러그인 (Node)

**파일:**
- 생성: `streamdeck/` 폴더. `package.json`, `rollup.config.mjs`, `tsconfig.json`, `.gitignore`는 `streamdeck-obs-browser-click`에서 이름만 바꿔 가져온다. 의존성은 `ws`를 빼고 `@elgato/streamdeck` 3.0.4만 둔다.
- 생성: `streamdeck/src/plugin.ts`, `streamdeck/src/bridge.ts`, `streamdeck/src/view.ts`, `streamdeck/src/actions.ts`
- 생성: `streamdeck/com.haeunga0822.monitor-bridge.sdPlugin/manifest.json`, `imgs/*.svg`, `.sdignore` (`logs` 제외)
- 생성: `streamdeck/scripts/sync-version.mjs`
- 테스트: `streamdeck/test/view.test.mjs`, `streamdeck/test/bridge.test.mjs`
- 생성(결과물, 커밋 대상): `src/MonitorBridge/StreamDeck/monitor-bridge.streamDeckPlugin`

**인터페이스:**
- `view.ts`:
  - `export type State = { connected: boolean; locked: boolean; active: 'game' | 'stream' }`
  - `export function parseState(line: string): State | null`: 잘못된 줄이면 null이다.
  - `export function viewFor(kind: 'lock' | 'quick', s: State | null): { image: string; title: string }`
    - 그림 경로는 `imgs/lock-off.svg`, `imgs/lock-on.svg`, `imgs/game.svg`, `imgs/stream.svg`, `imgs/offline-lock.svg`, `imgs/offline-quick.svg`이다.
    - `s`가 null이거나 `!connected`이면 offline 그림과 빈 제목을 준다.
- `bridge.ts`: `export class Bridge`
  - `constructor(path = '\\\\.\\pipe\\MonitorBridge.StreamDeck', retryMs = 2000)`
  - `onState(cb: (s: State | null) => void)`: 끊기면 null을 보낸다.
  - `press(kind: 'lock' | 'quick')`: 연결이 없으면 무시한다.
  - `start()`: `node:net`으로 접속하고 줄 단위로 읽는다. 끊기면 `retryMs` 뒤에 다시 접속한다.
- `actions.ts`: `lock`, `quick` 두 `SingletonAction`을 둔다.
  - 보이는 버튼(`this.actions`)마다 `setImage`와 `setTitle`을 부른다.
  - `onKeyDown`에서 `bridge.press(kind)`를 부른다.
  - `onWillAppear`에서 마지막 상태로 다시 그린다.
- manifest: `SDKVersion` 2, `Nodejs.Version` "20", `Software.MinimumVersion` "7.3", `Category` "Monitor Bridge", 동작 이름 "가두기"/"빠른 전환"이다. `PropertyInspectorPath`는 없다.
- SVG 그림은 트레이 아이콘의 B안 모양(`TrayContext.Icons.Render`)을 따라 그린다.
  - 가두기 켜짐은 `#C98A00`과 자물쇠이다.
  - 연결 안 됨은 회색 `#8A8A8A`이다.
- `npm run pack`은 다음 순서로 동작한다.
  1. `sync-version`이 `../src/MonitorBridge/MonitorBridge.csproj`의 `<Version>`을 읽어 manifest의 `Version`을 `x.y.z.0`으로, `package.json`의 버전을 `x.y.z`로 쓴다.
  2. `bundle`을 실행한다.
  3. `streamdeck pack ... --output release --force`를 실행한다.
  4. 결과 파일을 `../src/MonitorBridge/StreamDeck/monitor-bridge.streamDeckPlugin`으로 복사한다.

- [ ] **1단계: 테스트 (`node --test`)**
  - `viewFor('lock', {connected:true,locked:true,active:'game'})`는 `{image:'imgs/lock-on.svg', title:''}`이다.
  - `viewFor('lock', {connected:true,locked:false,active:'game'})`는 그림이 `lock-off`이다.
  - `viewFor('quick', {connected:true,locked:false,active:'stream'})`는 `{image:'imgs/stream.svg', title:'송출컴'}`이다. `active:'game'`이면 제목이 `'게임컴'`이다.
  - `viewFor('quick', null)`은 그림이 `offline-quick`이고 제목이 `''`이다. `viewFor('lock', {connected:false,...})`는 그림이 `offline-lock`이다.
  - `parseState('{"connected":true,"locked":false,"active":"game"}')`는 객체이다. `parseState('x')`와 `parseState('{"connected":true}')`는 null이다.
  - `bridge.test.mjs`: 테스트 안에서 `node:net`으로 임시 파이프 서버를 연다.
    - 서버가 상태 줄을 보내면 `onState`에 객체가 온다.
    - `press('quick')`을 부르면 서버가 `{"press":"quick"}\n`을 받는다.
    - 서버를 닫으면 `onState(null)`이 온다.
    - 서버를 다시 열면 `retryMs` 50으로 다시 접속된다.
- [ ] **2단계:** `cd streamdeck; npm install; npm test`를 실행하면 실패한다.
- [ ] **3단계:** 구현한다.
- [ ] **4단계:** `npm test`가 통과하고, `npm run pack`이 `src/MonitorBridge/StreamDeck/monitor-bridge.streamDeckPlugin`을 만든다.
- [ ] **5단계:** 커밋 `feat: Stream Deck plugin with lock and quick-switch buttons` (`node_modules`, `release`, `logs`는 커밋하지 않는다)

### 작업 6: 설치기, 설정 항목, 설정 창

**파일:**
- 생성: `src/MonitorBridge/Shared/StreamDeckInstaller.cs`
- 수정: `src/MonitorBridge/MonitorBridge.csproj`에 `<EmbeddedResource Include="StreamDeck\monitor-bridge.streamDeckPlugin" LogicalName="StreamDeckPlugin" />`를 넣는다.
- 수정: `src/MonitorBridge.Core/Config/AppConfig.cs`에 `public bool StreamDeckPlugin { get; set; }`를 넣는다.
- 수정: `src/MonitorBridge/UI/SettingsForm.cs`, `src/MonitorBridge/UI/TrayContext.cs`
- 테스트: `tests/MonitorBridge.Core.Tests/StreamDeckInstallerTests.cs`, `AppConfigTests.cs`

**인터페이스:**
- 사용하는 것: 작업 5의 결과물(포함 리소스 `StreamDeckPlugin`).
- 만드는 것: `internal sealed class StreamDeckInstaller`
  - `public const string Uuid = "com.haeunga0822.monitor-bridge";`
  - `public static string DefaultPluginsRoot`는 `%APPDATA%\Elgato\StreamDeck\Plugins`이다.
  - `public StreamDeckInstaller(string pluginsRoot, Func<Stream> package)`. 앱에서는 포함 리소스를 연다.
  - `public bool StreamDeckPresent`는 `pluginsRoot`의 상위 폴더(`...\StreamDeck`)가 있는지이다.
  - `public string? InstalledVersion()`, `public string PackagedVersion()`. 둘 다 manifest의 `Version` 값이다.
  - `public void Install()`: 폴더를 지우고 다시 푼다. 압축 안에서 `"<Uuid>.sdPlugin/"`으로 시작하는 항목만 풀고, 풀 경로가 설치 폴더 밖이면 `InvalidDataException`을 던진다.
  - `public void Uninstall()`: 우리 폴더만 지운다. 없으면 아무것도 하지 않는다.
  - `public bool EnsureCurrent()`: 설치되어 있고 버전이 다르면 `Install()` 하고 true를 돌려준다. 그 밖에는 false이다.
  - `public static void RestartStreamDeck()`: 실행 중인 `StreamDeck` 프로세스의 경로를 기억하고 끝낸다 (최대 5초 대기). 그다음 `explorer.exe "<경로>"`로 띄운다. 실행 중이 아니면 아무것도 하지 않는다.
- 설정 창
  - `_streamDeck` 체크박스와 안내 줄을 두 역할 모두에 보인다.
  - `StreamDeckPresent`가 false면 체크박스를 끄고 비활성으로 두고, "스트림덱 앱이 없어요"를 보여 준다.
  - `Result`에 값이 들어가야 한다.
- TrayContext
  - 시작할 때 `cfg.StreamDeckPlugin && EnsureCurrent()`이면 `RestartStreamDeck()`을 부른다. `Task.Run` 안에서 하고, 실패하면 `Notify`로 알린다.
  - 설정을 저장할 때 값이 바뀌었으면 `Install()` 또는 `Uninstall()`을 하고 `RestartStreamDeck()`을 부른다. 이것도 `Task.Run` 안에서 하고 실패하면 `Notify`로 알린다.
  - `SameConnection` 경로에서 `_cfg.StreamDeckPlugin = next.StreamDeckPlugin`을 복사해야 한다.
  - 알림 문구는 "스트림덱 플러그인을 설치하지 못했어요: {메시지}" 또는 "스트림덱 플러그인을 지우지 못했어요: {메시지}"이다.

- [ ] **1단계: 테스트.** 임시 폴더에 `StreamDeck\Plugins`를 만들고, 패키지는 테스트 안에서 `ZipArchive`로 만든다.
  - `InstallExtractsPluginFolder`: `manifest.json`이 생기고, `InstalledVersion()`이 패키지 버전과 같다.
  - `InstallReplacesOldFiles`: 예전 폴더에 있던 `old.txt`가 사라진다.
  - `UninstallRemovesOnlyOurFolder`: 옆의 `other.sdPlugin`은 남는다.
  - `EnsureCurrent`: 설치되어 있지 않으면 false이고 아무것도 생기지 않는다. 버전이 같으면 false이고, 다르면 true이며 다시 풀린다.
  - `RejectsEntriesOutsideFolder`: `"<Uuid>.sdPlugin/../evil.txt"` 항목이 있으면 `InvalidDataException`이 나고, 상위 폴더에 `evil.txt`가 생기지 않는다.
  - `StreamDeckPresentFollowsParentFolder`: 상위 폴더가 없으면 false이다.
  - `EmbeddedPluginMatchesAppVersion`: 포함 리소스의 manifest 버전이 앱 어셈블리 버전의 `Major.Minor.Build` + `.0`과 같다.
  - `AppConfigTests`: `StreamDeckPlugin = true`로 저장하고 다시 읽으면 true이다. 기본값은 false이다.
- [ ] **2단계:** `dotnet test --filter "StreamDeckInstaller|AppConfig"`를 실행하면 실패한다.
- [ ] **3단계:** 구현한다.
- [ ] **4단계:** `dotnet test`가 전부 통과한다.
- [ ] **5단계:** 커밋 `feat: install or remove the Stream Deck plugin from settings`

### 작업 7: 실제 장치 확인 (송출컴)

전역 메모 규칙을 따른다.
- 송출컴 Monitor Bridge 교체는 사용자에게 묻고 진행한다.
- 게임컴 교체는 사용자가 한다. 파일은 `monitor-bridge-share\new`에 두고 탐색기에서 선택해 둔다.

- [ ] **1단계:** `dotnet publish src/MonitorBridge -c Release -o <scratchpad>\pub`로 시험용 exe를 만들어 `C:\Users\Kimtan_StreamPC\monitor-bridge-share\new\`에 복사한다.
- [ ] **2단계:** 사용자 허락을 받고 송출컴을 교체한다 (작업 예약으로 관리자 권한 실행). 설정에서 체크박스를 켠다.
  - 예상 결과: 플러그인 폴더가 생긴다.
  - 예상 결과: 스트림덱이 다시 켜지고, 일반 권한이다 (권한 확인 방법 `TokenElevation` = 0).
  - 예상 결과: 기록에 오류가 없다.
- [ ] **3단계:** 플러그인 로그(`...sdPlugin\logs`)에서 파이프 접속 성공을 확인한다. 버튼을 배치하는 것과 누르는 확인은 사용자에게 부탁한다.
  - 확인할 것: 가두기를 누르면 게임컴이 가두기 단축키와 똑같이 움직이고, 주황 자물쇠가 바로 보인다.
  - 확인할 것: 빠른 전환을 누르면 제목이 "게임컴"/"송출컴"으로 바뀐다.
  - 확인할 것: 게임컴 키보드로 가두기를 바꾸면 버튼이 따라 바뀐다.
  - 확인할 것: 게임컴 Monitor Bridge를 끄면 버튼이 회색이 된다.
- [ ] **4단계:** 체크박스를 끈다. 예상 결과: 우리 폴더만 사라지고 스트림덱이 다시 켜진다.
- [ ] **5단계:** 결과를 사용자에게 알린다. 배포(버전 올리기, README와 PDF)는 사용자가 지시할 때 한다.
