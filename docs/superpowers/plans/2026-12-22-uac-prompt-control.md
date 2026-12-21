# 사용자 계정 컨트롤 창 조작 구현 계획

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**목표:** 송출컴에 UAC 확인 창이 떠 있는 동안에도 게임컴의 마우스와 키보드가 동작하게 하고, 설정 체크 하나로 켜고 끈다.

**구조:** 평소에는 지금처럼 `InputInjector`가 직접 입력한다. 확인 창이 있을 때만 `InputRoute`가 입력을 이름 있는 파이프로 도우미에 보낸다. 도우미는 작은 .NET Framework exe 하나이고, 서비스 역할(LocalSystem)이 사용자 세션에 입력 담당을 시스템 권한으로 띄운다.

**기술:** C# .NET 8 WinForms(본체), .NET Framework 4.8 x64(도우미, `Microsoft.NETFramework.ReferenceAssemblies.net48` 1.0.3은 빌드 때만 사용), xunit.

**설계 문서:** `docs/superpowers/specs/2026-12-22-uac-prompt-control-design.md`

## 전역 제약
- 서비스 이름 `MonitorBridgeUac`, LocalSystem, 수동 시작(`start= demand`). 파이프 이름 `MonitorBridge.Uac`.
- 설치 파일은 `C:\Program Files\Monitor Bridge\MonitorBridge.UacHelper.exe` 하나다. 다른 파일은 만들지 않고, 끌 때도 이 파일과 빈 폴더만 지운다.
- 파이프 권한: `SYSTEM`과 `Administrators`만 허용, `NETWORK`는 거부. 본체는 파이프의 주인이 `S-1-5-18`인지 확인한다.
- 도우미 명령은 이동, 버튼, 휠, 키, 모두 떼기 다섯 가지뿐이다.
- 확인 창 판단은 `Winlogon` 데스크톱 + 같은 세션의 `System32\consent.exe`, 또는 `Default` 데스크톱 + 맨 앞 창이 `consent.exe`. 0.1초 간격.
- 도우미 다시 띄우기는 5초 간격 최대 3번, 그 뒤 알림 한 번.
- 기본은 꺼짐. 켜짐 여부는 서비스가 있는지로 판단하고 `AppConfig`에는 넣지 않는다.
- 게임컴과의 메시지는 바꾸지 않는다.
- 화면 문구는 한국어. 체크박스 "사용자 계정 컨트롤 창도 게임컴에서 조작", 안내 "켜면 게임컴에서 이 PC의 관리자 확인 창을 누를 수 있어요. 게임컴을 다른 사람과 같이 쓰면 켜지 마세요."
- 이 PC의 UAC 설정은 사용자가 직접 바꾸고 되돌린다. 시험 전에 묻고, 방송 중에는 하지 않는다.
- 커밋 작성자 메일은 `37567425+KimTaehan0822@users.noreply.github.com`이다.

## 검토 중점
1. 버튼을 누른 채 확인 창이 뜨면(드래그 중, 더블클릭 중) 창이 닫힌 뒤 버튼이 눌린 채 남지 않아야 한다. → 작업 2
2. 도우미가 확인 창 도중에 죽으면 입력이 곧바로 직접 경로로 돌아가고, 연결이 살아 있어야 한다. → 작업 2, 4
3. 일반 권한 프로그램이 `MonitorBridge.Uac` 파이프를 먼저 만들어 두면 본체가 키 입력을 보내면 안 된다. → 작업 4
4. 도우미가 파이프를 읽지 않고 멈춰도 입력을 받는 스레드가 막히면 안 된다. → 작업 4
5. 예전 버전의 도우미가 실행 중일 때 새 버전으로 바뀌어도 파일 잠금 때문에 실패하면 안 된다. → 작업 5

---

### 작업 1: 최소 시험판으로 방법 확인 (버리는 코드)

**파일:** 스크래치패드에만 만든다. 저장소에는 넣지 않는다.

**결과물:** 시스템 권한 입력이 확인 창에 통하는지에 대한 답. 안 통하면 여기서 멈추고 설계를 다시 의논한다.

- [ ] **1단계:** net48 x64 exe를 만든다. 관리자 권한으로 실행하면 임시 서비스 `MonitorBridgeUacProbe`를 등록하고, 서비스는 자기 토큰을 복제해 `TokenSessionId`를 사용자 세션으로 바꾼 뒤 `CreateProcessAsUser`(`winsta0\default`)로 입력 담당을 띄운다. 입력 담당은 60초 동안 `OpenInputDesktop` → `SetThreadDesktop`을 반복한다. 확인 창을 찾으면 커서를 움직여 `GetCursorPos`와 비교하고, 창의 "아니요" 자리(맨 앞 창의 오른쪽 아래 1/4)를 누른 뒤 `consent.exe`가 사라졌는지 기록한다. 그래도 남아 있으면 `Esc`를 보내고 다시 기록한다. **"예"는 절대 누르지 않는다.** 끝나면 서비스를 지운다.
- [ ] **2단계:** 같은 동작을 시스템 권한 없이 관리자 권한만으로 하는 `--admin` 모드를 넣는다. 원인을 비교로 확인하기 위해서다.
- [ ] **3단계:** 사용자에게 시험해도 되는지 묻고, UAC 막대를 두 번째 칸으로 올려 달라고 한다. 이 PC의 원래 값은 `ConsentPromptBehaviorAdmin=0`, `PromptOnSecureDesktop=0`(맨 아래 칸)이다.
- [ ] **4단계:** 두 번째 칸과 세 번째 칸에서 각각 `--admin`과 시스템 권한 모드를 실행한다.
  기대 결과: `--admin`은 두 경우 모두 실패, 시스템 권한은 두 경우 모두 커서 이동과 누르기에 성공.
- [ ] **5단계:** `sc query MonitorBridgeUacProbe`가 1060(없음)인지 확인한다. 사용자에게 UAC를 원래 칸으로 되돌려 달라고 하고 레지스트리 값을 확인한다. 결과를 설계 문서의 "원인" 아래에 적고 커밋한다.

---

### 작업 2: 명령 형식, 확인 창 판단, 경로 전환

**파일:**
- 만들기: `src/MonitorBridge.Core/Protocol/MouseButtonKind.cs` (`Messages.cs`에서 열거형만 옮김)
- 만들기: `src/MonitorBridge.Core/Uac/UacCommand.cs`, `src/MonitorBridge.Core/Uac/PromptGate.cs`
- 만들기: `src/MonitorBridge/Receiver/InputRoute.cs`
- 수정: `src/MonitorBridge/Receiver/InputInjector.cs` (`: IInputSink`, `Tag = (IntPtr)0x4D425247`)
- 테스트: `tests/MonitorBridge.Core.Tests/UacCommandTests.cs`, `PromptGateTests.cs`, `InputRouteTests.cs`

**인터페이스 (만드는 것):**
```csharp
// MonitorBridge.Core.Uac. net48에서도 컴파일되어야 하므로 record, Span, init을 쓰지 않는다.
public enum UacOp : byte { Move = 1, Button = 2, Wheel = 3, Key = 4, ReleaseAll = 5 }
public struct UacCommand
{
    public const int Size = 12; // [op][flag1][flag2][0][x: int32 LE][y: int32 LE]
    public UacOp Op; public bool Flag1, Flag2; public int X, Y;
    public static UacCommand Move(int x, int y);
    public static UacCommand Button(MouseButtonKind b, bool down);      // X = b, Flag1 = down
    public static UacCommand Wheel(bool horizontal, int delta);         // Flag1 = horizontal, X = delta
    public static UacCommand Key(ushort scan, bool extended, bool down, ushort vk); // X = scan, Y = vk, Flag1 = extended, Flag2 = down
    public static UacCommand ReleaseAll();
    public byte[] ToBytes();
    public static bool TryRead(byte[] frame, out UacCommand c); // 길이, 종류, 버튼 0~4, scan/vk 0~65535, flag 0/1 검사
}
public static class PromptGate
{
    public static bool IsActive(string? desktop, Func<bool> consentRunning, Func<bool> consentInFront);
}
// MonitorBridge.Receiver
internal interface IInputSink
{
    void MoveTo(int osX, int osY);
    void Button(MouseButtonKind b, bool down);
    void Wheel(bool horizontal, int delta);
    void Key(ushort scan, bool extended, bool down, ushort vk = 0);
    void ReleaseAll();
}
internal sealed class InputRoute : IInputSink
{
    public InputRoute(IInputSink direct, IInputSink helper);
    public void SetPrompt(bool active); // 다른 스레드에서 불릴 수 있음
}
```

- [ ] **1단계: 실패하는 테스트를 쓴다**
```csharp
// UacCommandTests: 각 만들기 함수의 결과가 ToBytes -> TryRead 뒤에도 같다
[Fact] public void KeyRoundTrips()
{
    Assert.True(UacCommand.TryRead(UacCommand.Key(0x1E, true, false, 0x41).ToBytes(), out var c));
    Assert.Equal((UacOp.Key, true, false, 0x1E, 0x41), (c.Op, c.Flag1, c.Flag2, c.X, c.Y));
}
[Fact] public void MoveKeepsNegativeCoordinates()
{
    Assert.True(UacCommand.TryRead(UacCommand.Move(-1920, -5).ToBytes(), out var c));
    Assert.Equal((-1920, -5), (c.X, c.Y));
}
[Theory] // 모르는 종류, 없는 버튼, 범위를 벗어난 키, 0/1이 아닌 flag
[InlineData(new byte[] { 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0 })]
[InlineData(new byte[] { 6, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0 })]
[InlineData(new byte[] { 2, 1, 0, 0, 5, 0, 0, 0, 0, 0, 0, 0 })]
[InlineData(new byte[] { 4, 0, 1, 0, 0, 0, 1, 0, 0, 0, 0, 0 })]
[InlineData(new byte[] { 1, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0 })]
[InlineData(new byte[] { 1, 0, 0 })]
public void RejectsBadFrames(byte[] f) => Assert.False(UacCommand.TryRead(f, out _));

// PromptGateTests
[Theory]
[InlineData("Winlogon", true, false, true)]
[InlineData("Winlogon", false, false, false)] // 잠금 화면, 로그인 화면
[InlineData("Default", true, true, true)]
[InlineData("Default", true, false, false)]
[InlineData("Screen-saver", true, true, false)]
[InlineData(null, true, true, false)]
public void Decides(string? desktop, bool running, bool front, bool expected) =>
    Assert.Equal(expected, PromptGate.IsActive(desktop, () => running, () => front));
[Fact] public void DoesNotListProcessesOnTheNormalDesktop() =>
    PromptGate.IsActive("Default", () => throw new Exception("consentRunning"), () => false);

// InputRouteTests: 호출을 문자열로 적는 가짜 IInputSink(FakeSink, List<string> Calls) 두 개를 쓴다
// - GoesDirectWithoutPrompt: SetPrompt 없이 MoveTo(1,2) -> direct ["move 1,2"], helper 비어 있음
// - PromptSendsToHelper: MoveTo(5,6); SetPrompt(true); Button(Left,true)
//     -> helper ["move 5,6", "down Left"], direct ["move 5,6"]
// - ReturningReleasesWhatDirectHeld: Button(Left,true); SetPrompt(true); Button(Left,false); SetPrompt(false)
//     -> direct의 마지막 호출에 "releaseall"이 있고 그 뒤에 마지막 좌표로 이동
// - ReleaseAllReachesBoth: SetPrompt(true); ReleaseAll() -> 양쪽 모두 "releaseall"
// - SameStateTwiceDoesNothing: SetPrompt(true) 두 번 -> helper의 "move"는 한 번
// - NoMoveBeforeFirstPosition: 이동한 적 없이 SetPrompt(true) -> helper 비어 있음
```
- [ ] **2단계:** `dotnet test --filter "UacCommandTests|PromptGateTests|InputRouteTests"` → 형식이 없어서 컴파일 실패.
- [ ] **3단계:** 구현한다. `InputRoute`는 모든 메서드와 `SetPrompt`를 같은 잠금으로 감싼다.
- [ ] **4단계:** 같은 명령 → 모두 통과. 전체 `dotnet test`도 통과(기존 259개 포함).
- [ ] **5단계:** 커밋 `feat: input route for UAC prompts`.

---

### 작업 3: 도우미 exe

**파일:**
- 만들기: `src/MonitorBridge.UacHelper/MonitorBridge.UacHelper.csproj`, `app.manifest`, `Program.cs`, `HelperService.cs`, `Agent.cs`, `HelperNative.cs`
- 수정: `src/MonitorBridge/MonitorBridge.csproj`, `MonitorBridge.sln`
- 테스트: `tests/MonitorBridge.Core.Tests/UacHelperResourceTests.cs`

**인터페이스:**
- 쓰는 것: 작업 2의 `UacCommand`, `PromptGate`, `IInputSink`, 기존 `InputInjector`와 `Win32`. 파일 링크(`<Compile Include Link>`)로 가져온다.
- 만드는 것:
  - 실행 인자 `--service`(서비스 관리자가 실행), `--agent`(서비스가 실행). 인자가 없거나 다르면 종료 코드 1로 끝난다.
  - 서비스 시작 인자 1개: 세션 번호(정수). 잘못되면 바로 멈춘다.
  - 파이프: 본체 → 도우미는 `UacCommand` 12바이트 단위. 도우미 → 본체는 상태 1바이트(0 없음, 1 있음). 접속 직후 한 번, 바뀔 때마다 보낸다.
  - 리소스 이름 `UacHelper`.

- [ ] **1단계: 실패하는 테스트를 쓴다**
```csharp
[Fact] public void HelperIsEmbeddedAsAnExe()
{
    using var s = typeof(MonitorBridge.Receiver.InputRoute).Assembly.GetManifestResourceStream("UacHelper");
    Assert.NotNull(s);
    Assert.Equal((byte)'M', s!.ReadByte());
    Assert.Equal((byte)'Z', s.ReadByte());
}
```
- [ ] **2단계:** `dotnet test --filter UacHelperResourceTests` → `Assert.NotNull` 실패.
- [ ] **3단계: 프로젝트를 만든다.** `net48`, `WinExe`, `PlatformTarget` x64, `LangVersion` latest, `Nullable` enable, 참조 `System.ServiceProcess`. manifest는 `asInvoker`와 `PerMonitorV2`. 본체 csproj는 `ProjectReference`(`ReferenceOutputAssembly="false"`)로 먼저 빌드하고 나온 exe를 `EmbeddedResource`로 넣는다. 본체의 `RuntimeIdentifier`, `SelfContained`, `PublishSingleFile`은 도우미로 넘기지 않는다.
- [ ] **4단계: `HelperService`.** 작업 1에서 통한 순서로 `--agent`를 띄우고, 그 프로세스가 끝나면 서비스도 멈춘다. 서비스가 멈추면 입력 담당을 끝낸다.
- [ ] **5단계: `Agent`.**
  - 파이프를 최대 1개, 전역 제약의 권한으로 만든다. 주인은 `PipeSecurity.SetOwner`로 `S-1-5-18`을 직접 지정한다(시스템 계정이 만든 개체의 기본 주인은 `Administrators`일 수 있어, 지정하지 않으면 본체의 주인 확인이 실패한다). 같은 이름이 이미 있으면 끝낸다. 15초 안에 접속이 없거나 접속이 끊기면 끝낸다.
  - 읽기 스레드는 12바이트씩 읽어 큐에 넣는다. `TryRead`가 거짓이면 연결을 끊고 끝낸다.
  - 입력 스레드 하나가 큐를 처리하고 0.1초마다 상태를 확인한다. 마우스가 계속 움직여도 확인이 밀리지 않도록 경과 시간으로 잰다. 입력 데스크톱이 바뀌면 그 스레드를 새 데스크톱에 붙인다.
  - 상태가 없음이면 명령을 버린다. 있음 → 없음이 되거나 끝날 때 `InputInjector.ReleaseAll()`을 부른다.
  - `consent.exe`는 세션 번호와 전체 경로(`%SystemRoot%\System32\consent.exe`)까지 비교한다.
- [ ] **6단계:** `dotnet test` 전체 통과. `git clean -xdn`으로 지워질 목록을 확인한 뒤 새 폴더에 `git clone`해서 `dotnet publish src/MonitorBridge -c Release`가 되는지 본다.
- [ ] **7단계:** 커밋 `feat: SYSTEM helper that types into UAC prompts`.

---

### 작업 4: 본체와 도우미 연결

**파일:**
- 만들기: `src/MonitorBridge/Receiver/UacLink.cs`
- 수정: `src/MonitorBridge/Receiver/ReceiverService.cs`
- 테스트: `tests/MonitorBridge.Core.Tests/UacLinkTests.cs`

**인터페이스:**
- 쓰는 것: 작업 2의 `IInputSink`, `InputRoute`, `UacCommand`. 작업 3의 파이프 형식.
- 만드는 것:
```csharp
internal sealed class UacLink : IInputSink, IDisposable
{
    public const string DefaultName = "MonitorBridge.Uac";
    // startHelper: 서비스를 시작한다(true = 시작됨). trustedOwner: 파이프 주인 SID(실제로는 S-1-5-18).
    public UacLink(string pipeName, Func<bool> startHelper, SecurityIdentifier trustedOwner, Action<string> notify, TimeSpan retryDelay);
    public event Action<bool>? PromptChanged; // 끊기면 언제나 false를 알린다
    public void Start();
    public void Dispose(); // 파이프를 닫는다. 도우미는 스스로 끝난다
}
// ReceiverService
public ReceiverService(AppConfig cfg, Action<string> notify, UacLink? uac = null);
```

- [ ] **1단계: 실패하는 테스트를 쓴다.** 테스트 안에서 `NamedPipeServerStream`으로 가짜 도우미를 만든다. 파이프 이름은 테스트마다 새로 만들고, `trustedOwner`는 가짜 파이프에 실제로 붙은 주인으로 준다.
```csharp
// - StatusByteRaisesPromptChanged: 도우미가 1을 쓰면 PromptChanged(true)
// - CommandsArriveInOrder: MoveTo(3,4), Button(Left,true) -> 도우미가 읽은 24바이트가 두 명령과 같다
// - WrongOwnerGetsNothing: trustedOwner를 S-1-5-18로 주면 접속을 끊고, 도우미는 0바이트를 읽고, PromptChanged(true)가 오지 않는다
// - StuckHelperNeverBlocks: 도우미가 읽지 않을 때 MoveTo를 100,000번 불러도 2초 안에 끝나고, PromptChanged(false)가 온다
// - DisconnectRaisesFalse: 1을 보낸 뒤 도우미가 끊으면 PromptChanged(false)
// - GivesUpAfterThreeRetriesAndNotifiesOnce: startHelper가 늘 false면 처음 1번 + 다시 3번 = 4번 부르고 notify는 1번
```
- [ ] **2단계:** `dotnet test --filter UacLinkTests` → 컴파일 실패.
- [ ] **3단계: `UacLink`를 구현한다.** 쓰기는 크기 1024의 큐와 쓰기 작업 하나로 한다. 큐가 가득 차면 도우미가 멈춘 것으로 보고 연결을 끊는다. 접속에 성공해 상태를 받으면 다시 시도한 횟수를 0으로 돌린다. 알림 문구는 "사용자 계정 컨트롤 창 조작 도우미가 실행되지 않아요. 설정에서 껐다가 다시 켜 보세요."
- [ ] **4단계: `ReceiverService`를 바꾼다.** `uac`가 있으면 `InputRoute`를 만들어 `OnReceived`의 이동·버튼·휠·키·모두 떼기와 연결 끊김·`Dispose`의 `ReleaseAll`을 거기로 보내고, `PromptChanged`를 `SetPrompt`에 잇는다. `Dispose`에서 이벤트를 푼다. `uac`가 없으면 `_injector`를 직접 쓰는 지금 경로 그대로다.
- [ ] **5단계:** 전체 `dotnet test` 통과. 커밋 `feat: route input to the UAC helper while a prompt is open`.

---

### 작업 5: 켜기, 끄기, 업데이트와 설정 창

**파일:**
- 만들기: `src/MonitorBridge/Shared/UacHelperSetup.cs`
- 수정: `src/MonitorBridge/Program.cs`, `src/MonitorBridge/UI/SettingsForm.cs`, `src/MonitorBridge/UI/TrayContext.cs`
- 테스트: `tests/MonitorBridge.Core.Tests/UacHelperSetupTests.cs`

**인터페이스:**
- 쓰는 것: 작업 3의 리소스 `UacHelper`와 서비스 인자, 작업 4의 `UacLink`.
- 만드는 것:
```csharp
internal sealed class UacHelperSetup
{
    // sc: sc.exe를 인자 목록으로 실행하고 종료 코드를 돌려준다. 테스트에서는 가짜를 쓴다.
    public UacHelperSetup(string dir, byte[] embedded, Func<string[], int> sc);
    public static UacHelperSetup ForThisPc();
    public bool IsInstalled();                // sc query MonitorBridgeUac == 0
    public bool Set(bool on);                 // 관리자가 아니면 runas로 --uac-helper on|off를 실행
    public bool ApplyElevated(bool on);
    public bool UpdateAndStart(int sessionId); // 파일이 embedded와 다르면 멈추고 바꾼 뒤 시작
}
```
- 명령줄 `--uac-helper on|off`: `--autostart`와 같은 자리에서 처리하고 성공이면 0.
- `SettingsForm.UacHelper`(bool): 저장할 때의 체크 상태. `AppConfig`에는 넣지 않는다.

- [ ] **1단계: 실패하는 테스트를 쓴다.** 임시 폴더와 `sc` 호출을 기록하는 가짜를 쓴다.
```csharp
// - OnWritesHelperAndCreatesService: 파일 내용 == embedded, create 인자에 "MonitorBridgeUac", "start=", "demand",
//     "obj=", "LocalSystem"이 있고, binPath 값은 "\"<dir>\\MonitorBridge.UacHelper.exe\" --service" (따옴표 포함)
// - OnFailsWhenCreateFails: create가 5를 돌려주면 false이고 파일과 폴더가 남지 않는다
// - OffRemovesOnlyOurFile: 폴더에 다른 파일 keep.txt가 있으면 도우미만 지우고 keep.txt와 폴더는 남긴다
// - OffRemovesEmptyFolder
// - UpdateReplacesDifferentHelper: 옛 파일이면 stop -> 파일 교체 -> start 순서, create는 부르지 않는다
// - SameHelperIsNotStopped: 내용이 같으면 stop 없이 start "MonitorBridgeUac" "<세션>"
// - UpdateWaitsForLockedFile: 다른 스레드가 파일을 1초 동안 잠가도 성공한다
```
- [ ] **2단계:** `dotnet test --filter UacHelperSetupTests` → 컴파일 실패.
- [ ] **3단계:** 구현한다. 잠긴 파일은 0.2초 간격으로 최대 10초 기다린다. 이미 실행 중(1056)은 시작 성공으로 본다. 폴더는 `SpecialFolder.ProgramFiles` 아래 `Monitor Bridge`.
- [ ] **4단계: 설정 창.** 체크박스와 안내 문구를 `_autoStart` 바로 아래에 넣고 `ApplyRole`에서 송출컴일 때만 보인다. 처음 값은 `IsInstalled()`.
- [ ] **5단계: `TrayContext`.** `UacLink`는 스트림덱 파이프처럼 앱이 살아 있는 동안 하나만 둔다. 설정을 저장해 서비스를 다시 시작해도 도우미가 껐다 켜지지 않는다. 송출컴 + 관리자 권한 + `IsInstalled()`일 때만 만들고, 끄거나 게임컴으로 바꾸면 닫는다. 끌 때는 `UacLink`를 먼저 닫고 `Set(false)`를 부른다. 체크가 바뀌면 `ReceiverService`를 다시 시작해 새 연결을 넘긴다. 실패 알림은 "사용자 계정 컨트롤 창 설정을 바꾸지 못했어요. 관리자 권한 확인 창에서 '예'를 눌러야 해요."
- [ ] **6단계:** 전체 `dotnet test` 통과. `--render-settings <png> --receiver`와 `--render-settings <png>`로 그림을 만들어 송출컴에만 보이는지, 글자가 잘리지 않는지 눈으로 확인한다.
- [ ] **7단계:** 커밋 `feat: setting to control UAC prompts from the game PC`.

---

### 작업 6: 문서와 실제 PC 확인

**파일:** `README.md`, `README.en.md`, `README.ja.md`, `docs/manual/manual.{ko,en,ja}.html`과 PDF

- [ ] **1단계: 문서.** 세 언어 모두에 설정 표 한 줄, 문제 해결 한 줄("송출컴에 관리자 확인 창이 뜨면 마우스가 멈춤"), 보안 주의, "프로그램을 지우기 전에 이 설정을 먼저 끄세요"를 넣는다. "지원하지 않는 것"에서 UAC 창은 빼고 Ctrl+Alt+Del과 로그인 화면은 남긴다. Monitor Bridge가 관리자 권한이 아닐 때 처음 켜면 확인 창이 뜨므로 송출컴에 연결된 마우스로 눌러야 한다고 적는다.
- [ ] **2단계:** `dotnet publish`로 만든 exe와 도우미를 윈도우 디펜더로 검사한다(`MpCmdRun.exe -Scan -ScanType 3 -File <경로>`). 기대 결과: 위협 없음.
- [ ] **3단계:** 사용자에게 묻고 송출컴을 새 버전으로 바꾼 뒤, 설계 문서의 "실제 PC에서" 목록을 하나씩 확인한다. 이 PC에서 할 수 없는 것(마우스 없는 PC, 배율이 다른 모니터)은 다른 사람 PC에서 확인할 목록으로 사용자에게 준다.
- [ ] **4단계:** 평소 마우스 이동이 예전과 같은지, 설정을 끈 뒤 `sc query MonitorBridgeUac`가 1060이고 폴더가 없는지 확인한다.
- [ ] **5단계:** 커밋 `docs: controlling UAC prompts`. 버전 올리기와 배포는 사용자가 정한다.
