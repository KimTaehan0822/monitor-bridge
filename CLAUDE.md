# Monitor Bridge 작업 안내

두 PC가 키보드와 마우스 하나를 같이 쓰게 하는 윈도우 트레이 프로그램이에요.
- **게임컴(호스트):** 키보드와 마우스가 연결된 PC. 화면이 캡처보드로 방송돼요.
- **송출컴(수신):** OBS와 스트림덱이 도는 PC. 게임컴 입력을 받아서 재생해요.

이 PC만의 경로, IP, 교체 방법은 `CLAUDE.local.md`에 있어요(저장소에는 올리지 않음).

## 구조
| 폴더 | 내용 |
|---|---|
| `src/MonitorBridge.Core` | 화면 없는 공용 코드(통신 형식, 배치, 설정). 테스트 대상 |
| `src/MonitorBridge` | 트레이 앱(.NET 8 WinForms). 단일 exe로 배포 |
| `src/MonitorBridge.UacHelper` | 사용자 계정 컨트롤 창 도우미(.NET Framework 4.8, 시스템 권한 서비스). 본체 exe 안에 리소스 `UacHelper`로 들어감 |
| `streamdeck/` | 스트림덱 플러그인. `npm run pack`이 본체의 `src/MonitorBridge/StreamDeck/`에 넣음 |
| `tests/MonitorBridge.Core.Tests` | xunit 테스트. `dotnet test` (출력이 한국어라 "통과!"를 찾기) |
| `docs/manual` | 3개 언어 설명서 HTML과 PDF. `node docs/manual/make-pdf.mjs` |
| `docs/superpowers` | 기능마다 설계(specs)와 계획(plans). 커밋해 둠 |

## 작업 방식
- 기능 하나는 브랜치 하나(`feat/...`, `fix/...`)에서 만들고, 끝나면 `main`에 `--ff-only`로 합쳐요.
- 큰 기능: 설계 → 계획 → 사용자 확인 → 구현. 지난 기능의 설계와 계획은 `docs/superpowers`에서 찾아요.
- 화면에 보이는 문구는 모두 한국어예요. README와 설명서는 한국어, 영어, 일본어 세 벌이에요.
- **게임컴 화면은 방송돼요.** 게임컴에 창이나 오버레이를 띄우지 말고, 트레이 알림과 설정 창을 써요.
- 마우스를 숨기거나 입력을 가로채는 프로그램(Monitor Bridge 자신 포함)은 사용자에게 묻고 실행해요.
- 게임컴과 주고받는 메시지 형식을 바꾸면 예전 버전과의 연결을 꼭 확인해요(버전이 달라도 키보드와 마우스는 돼야 함).
- 파일을 PowerShell `Set-Content`로 고치면 BOM이 붙어요. csproj, json은 `sed`나 편집 도구로 고쳐요.

## 배포 순서
버전 번호는 **사용자가 정해요.** 말이 없으면 먼저 물어봐요.
1. 버전 올리기(`sed`):
   - `src/MonitorBridge/MonitorBridge.csproj`의 `<Version>x.y.z</Version>`
   - `streamdeck/com.haeunga0822.monitor-bridge.sdPlugin/manifest.json`의 `"Version": "x.y.z.0"`
   - `streamdeck/package.json`의 `"version": "x.y.z"`
2. `cd streamdeck && npm run pack` (플러그인을 다시 묶어 본체에 넣음)
3. README 3개와 `docs/manual/manual.{ko,en,ja}.html`에 새 기능을 적고, 설명서의 `<time>` 줄을 오늘 날짜와 새 버전으로 바꿔요.
4. `node docs/manual/make-pdf.mjs`로 PDF 3개를 만들고, PDF에 새 버전과 새 내용이 들어갔는지 확인해요. 글꼴은 Noto Sans KR(일본어 한자는 Noto Sans JP)이에요.
5. `dotnet test` 통과 확인.
6. 커밋 `release: vx.y.z`, `main` 푸시.
7. `dotnet publish src/MonitorBridge -c Release -o <임시 폴더>`
8. 압축 파일 `Monitor-Bridge-vx.y.z.zip`: `MonitorBridge.exe`, PDF 3개, `LICENSE`를 `LICENSE.txt`로, `THIRD-PARTY-NOTICES.txt`.
9. `gh release create vx.y.z <zip> --title vx.y.z --notes-file <노트>`. 노트는 한국어로 "새 기능 / 고친 점 / 주의 / 압축 파일 내용" 형식이에요.
10. 게임컴용 exe를 넘길 준비(경로는 `CLAUDE.local.md`).

## 알려진 문제
- 테스트가 실제 기록 파일 `%AppData%\MonitorBridge\log.txt`에 글을 남겨요. 기록을 볼 때 테스트 줄(예: `MonitorBridge.Core.Tests` 스택)은 무시해요.
