# 대기 중인 파일 목록 + 전송 속도 두 가지 구현 계획

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 복사한 파일 목록을 모든 PC의 전송 창과 설정 '파일' 탭에서 보고, 항목을 빼면 모든 PC에서 같이 빠지게 한다.

**Architecture:** 복사한 PC가 `FileListOffer` 바로 뒤에 `FileListItems`(32)를 보낸다. 메인컴은 `RelayedOffer`처럼 다른 새 판 서브컴퓨터에게 전한다. 빼기는 `FileListRemove`(33)로 복사한 PC에 가고(필요하면 메인컴이 전함), 복사한 PC는 남은 경로로 `offer()`를 다시 불러 새 목록을 보낸다. 화면은 1초마다 `FileTransfer::list_view()`를 읽는다.

**Tech Stack:** Rust 작업 공간 `rust/` (mb-core, mb-app), Slint 1.19, C# CompatPeer(호환 시험).

**Spec:** `docs/superpowers/specs/2026-12-23-pending-file-list-design.md` (작업 1~4), `docs/superpowers/specs/2026-12-23-speed-modes-design.md` (작업 5~8)

**속도 기능 요약:** 기본/빠른 전송 두 상태와 두 값(기본 속도, 빠른 전송 속도)을 메인컴이 기준으로 들고 모든 새 판 PC에 맞춘다. 각 PC의 "내 속도"는 상태에 따라 고른 값이고, 바뀌면 지금 있는 `PeerSpeed`를 다시 보낸다.

## Global Constraints
- 화면에 보이는 문구는 모두 한국어. 용어는 `메인컴`/`서브컴퓨터`.
- 목록 창은 사용자가 직접 열 때만 뜬다. 복사로 저절로 열리는 창은 없다(메인컴 화면은 방송).
- 예전 판(C# 0.7.0, Rust 0.8.0)과 섞어도 연결·키보드·마우스·지금의 파일 전송이 그대로 돼야 한다.
- 항목은 200개까지 보낸다(`MAX_ITEMS = 200`), 나머지는 `more`. 디코더는 200개 넘는 목록을 거부한다.
- 빼기는 목록에서만 뺀다. 원래 파일을 지우는 코드는 없다.
- 입력 훅 경로에 잠금·할당을 더하지 않는다. 네트워크 입출력이나 UI 호출 중에 잠금을 잡지 않는다.
- 커밋: `git -c user.email=37567425+KimTaehan0822@users.noreply.github.com commit ...`, 메시지 끝에 `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.
- 속도: 상태는 껐다 켜면 항상 기본. 값은 0..=1000(0 = 제한 없음). 값·상태가 바뀌어도 연결을 다시 시작하지 않는다(`apply_in_place` 경로).
- 실제 앱을 켜거나 훅을 설치하거나 사용자의 Monitor Bridge·설정 파일을 건드리지 않는다. PowerShell `Set-Content`로 파일을 고치지 않는다.

## Review Focus
1. 예전 판이 복사한 경우: `FileListItems`가 오지 않아도 지금처럼 붙여넣을 수 있고, 화면은 "예전 버전 PC가 복사해서 목록을 볼 수 없어요. 개수와 크기만 보여요."를 보여야 한다(작업 2 시험).
2. 빼기와 다시 복사가 겹칠 때: id가 다른 `FileListRemove`는 무시되어야 한다(작업 2 시험).
3. 전송 중·대기 중인 목록에서 빼기: 무시되고, 화면은 "빼기"를 막아야 한다(작업 2, 4 시험).
4. 마지막 항목을 빼면 빈 목록이 가서 붙여넣을 때 "가져올 파일이 없어요" 계열 문구가 나와야 한다(작업 2 시험).
5. `FileListItems`가 `FileListOffer`보다 먼저 처리되면 안 된다: 둘 다 같은 `file_q` 순서로 처리(작업 3 시험).

---

### Task 1: 메시지 32·33

**Files:**
- Modify: `rust/crates/mb-core/src/protocol/messages.rs` (enum `Message`, 새 `FileItem`)
- Modify: `rust/crates/mb-core/src/protocol/codec.rs` (encode/decode, `read_items`, 테스트 `all()`)
- Modify: `rust/crates/mb-core/tests/compat_channel.rs` (`compat_old_peer_ignores_new_messages`에 32·33 추가)

**Interfaces:**
- Produces: `pub struct FileItem { pub name: String, pub bytes: i64, pub folder: bool }`(Debug, Clone, PartialEq), `Message::FileListItems { from_pc_id: String, id: Guid16, items: Vec<FileItem>, more: i32 }`(번호 32), `Message::FileListRemove { owner_pc_id: String, id: Guid16, index: i32 }`(번호 33), `pub const MAX_ITEMS: usize = 200` in messages.rs.
- 쓰는 순서: 32 = from_pc_id, id(16바이트), 개수 i32, 항목마다 name, bytes i64, folder bool(u8 0/1), more i32. 33 = owner_pc_id, id, index i32. 기존 `PcList`와 같은 Writer/Reader 함수를 쓴다.

- [ ] **Step 1:** 테스트 `all()`에 `FileListItems { from_pc_id: "RX1".into(), id: ID, items: vec![FileItem{name:"a.mp4".into(),bytes:5,folder:false}, FileItem{name:"썸네일".into(),bytes:0,folder:true}], more: 3 }`와 `FileListRemove { owner_pc_id: String::new(), id: ID, index: 1 }`를 넣고(왕복 시험이 자동으로 돎), 새 테스트 `items_count_over_200_is_refused`: 개수 201로 손으로 쓴 바이트를 `decode`하면 `Err`.
- [ ] **Step 2:** `cd rust && cargo test -p mb-core protocol` → 컴파일 실패(FAIL).
- [ ] **Step 3:** 구현. 개수가 `0..=MAX_ITEMS` 밖이면 `DecodeError::Invalid("Bad item count")`, `more < 0`이면 `Invalid`.
- [ ] **Step 4:** compat 시험에 두 메시지를 보내고 그 뒤 `Ping`/기존 확인이 그대로 통과하는지 넣는다. `cargo test -p mb-core` 전부 통과(compat는 `dotnet`이 필요, 기존과 같음).
- [ ] **Step 5:** 커밋 `feat(files): messages 32 FileListItems and 33 FileListRemove`.

### Task 2: 복사한 PC와 받는 PC의 목록 상태 (mb-core `FileTransfer`)

**Files:**
- Modify: `rust/crates/mb-core/src/files/transfer.rs`

**Interfaces:**
- Consumes: Task 1의 `FileItem`, 두 메시지.
- Produces:
  - `pub struct ListView { pub owner: Option<String> /* None = 이 PC가 복사, Some("") = 서브컴퓨터에서 본 메인컴 */, pub from_label: String, pub id: Guid16, pub items: Vec<FileItem>, pub more: i32, pub count: i32, pub total_bytes: i64, pub known: bool /* false = 예전 판이라 목록 없음 */, pub locked: bool /* 전송·대기 중이라 빼기 불가 */ }`
  - `impl FileTransfer { pub fn list_view(&self) -> Option<ListView>; pub fn remove_item(&self, owner: Option<&str>, id: Guid16, index: i32) }`
  - `remove_item`: owner가 `None`이면 직접 처리, `Some(pc)`이면 `(cb.send)(pc, FileListRemove{owner_pc_id: pc, id, index})`. 메인컴이 아닌 PC끼리 전달은 Task 3이 한다.
- 규칙:
  - `offer()`가 경로마다 `FileBundle::plan(&[p])`로 크기를 구해 `offer_items`에 저장하고, `FileListOffer`를 보낸 **바로 뒤, 같은 잠금 안에서** `FileListItems { from_pc_id: "", id, items(앞 200개), more }`를 `EVERY_PC`로 보낸다. 빈 목록이면 보내지 않는다.
  - `on_message(from, FileListItems{..})`: `pending`이 `(from 또는 from_pc_id, 같은 id)`일 때만 `pending_items`에 저장. 새 `FileListOffer`를 받으면 `pending_items`를 지운다(다른 id).
  - `on_message(_, FileListRemove{id, index, ..})`(복사한 PC): `id == offer_id`이고, `sending`이 이 id가 아니고, `waiting`에 `Send{id}`가 없고, `index`가 `offer_paths` 범위면 그 경로를 빼고 `self.offer(&남은)` 호출. 남은 것이 없으면 기존 "복사 해제" 경로(`offer_id=NO_ID`, 빈 `FileListOffer` 전송)를 탄다. 아니면 무시하고 `log::info` 한 줄.
  - `list_view()`: 이 PC가 복사한 목록이 더 최근이면 그것(owner `None`), 아니면 `pending` + `pending_items`. 무엇이 더 최근인지는 마지막으로 바뀐 쪽(`offer` 또는 `pending` 갱신 시 증가하는 `list_seq`)으로 정한다. `from_label`은 `peer_label(owner)`, 이 PC면 "이 PC". `locked`는 위의 전송·대기 조건.

- [ ] **Step 1:** 실패하는 시험 작성(기존 `FileTransfer` 시험 도우미 사용):
  - `offer_sends_items_right_after_the_offer` — 보낸 메시지 순서가 `[FileListOffer, FileListItems]`, items의 이름·폴더·크기가 맞음, 201개 경로면 items 200개 `more == 1`.
  - `remove_reoffers_the_rest_with_a_new_id` — 3개 제안 후 `FileListRemove{id, index:1}` → 새 `FileListOffer`(count 2, 다른 id)와 items 2개가 나감.
  - `remove_with_an_old_id_or_bad_index_is_ignored` — 나가는 메시지 없음.
  - `remove_while_sending_or_waiting_is_ignored_and_view_is_locked` — `list_view().locked == true`, 메시지 없음.
  - `removing_the_last_item_clears_the_offer` — 빈 `FileListOffer`(count 0)이 나감.
  - `pending_items_follow_their_offer` — `FileListOffer(id A)` 뒤 `FileListItems(id A)` → `list_view().known == true`, 이어서 `FileListOffer(id B)` → `known == false`, `count`는 B의 값.
  - `old_build_offer_shows_counts_only` — items 없이 offer만 → `known == false`, `count`/`total_bytes`는 offer 값.
- [ ] **Step 2:** `cargo test -p mb-core files::transfer` → FAIL.
- [ ] **Step 3:** 구현.
- [ ] **Step 4:** `cargo test -p mb-core` 통과.
- [ ] **Step 5:** 커밋 `feat(files): copied-file list kept on every PC; removing an item re-offers the rest`.

### Task 3: 메인컴 전달과 빼기 경로 (mb-app `ClipboardSync`)

**Files:**
- Modify: `rust/crates/mb-app/src/clipboard_sync.rs`

**Interfaces:**
- Consumes: Task 2의 `list_view`, `remove_item`.
- Produces: `impl ClipboardSync { pub fn list_view(&self) -> Option<ListView>; pub fn remove_item(&self, owner: Option<&str>, id: Guid16, index: i32) }`(FileTransfer에 그대로 넘김).
- 규칙:
  - `on_message`에서 `FileListItems`는 `FileListOffer`와 같은 조건(이름 있는 새 판 링크)일 때 메인컴이 `from_pc_id`를 `from`으로 채워 다른 새 판 링크에 전하고, 자기도 `file_q`로 처리한다(순서 유지). 서브컴퓨터가 메인컴 링크에서 받은 `from_pc_id`가 비어 있지 않으면 그 PC의 것으로 `file_q`에 넣는다(`RelayedOffer`와 같음).
  - `FileListRemove{owner_pc_id, ..}`: 메인컴에서 owner가 ""이면 자기 `FileTransfer`로, 아니면 그 owner 링크로 그대로 보낸다. 서브컴퓨터는 받은 것을 자기 `FileTransfer`로 넘긴다.
  - 서브컴퓨터의 `remove_item(owner)`: `None`(자기)이면 직접, `Some(pc)`면 메인컴 링크로 `FileListRemove{owner_pc_id: pc}`를 보낸다. 메인컴이 복사했으면 서브컴퓨터 쪽 `pending`의 from이 ""이므로 `Some("")`가 되어 메인컴이 자기 것으로 처리한다.
  - 메인컴의 `remove_item(Some(pc))`: 그 pc 링크로 바로 보낸다.

- [ ] **Step 1:** 실패하는 시험(기존 세 PC 도우미 `three_with` 등 사용):
  - `items_from_one_receiver_reach_the_others_in_order` — RX1이 복사 → RX2의 `list_view()`가 RX1 항목을 보여 줌, RX2가 받은 메시지 순서가 offer 다음 items.
  - `remove_on_another_receiver_goes_through_the_main_pc` — RX2에서 `remove_item(Some("RX1"), id, 0)` → RX1이 새 목록을 내고, 메인컴과 RX2의 `list_view()`에 항목이 하나 줄어 있음.
  - `remove_on_a_receiver_for_the_main_pcs_copy` — 메인컴이 복사, RX1이 빼기 → 메인컴이 새 목록.
  - `old_build_link_gets_no_items` — 새 판이 아닌 링크에는 `FileListItems`를 보내지 않음.
- [ ] **Step 2:** `cargo test -p mb-app clipboard_sync` → FAIL.
- [ ] **Step 3:** 구현.
- [ ] **Step 4:** `cargo test -p mb-app` 통과.
- [ ] **Step 5:** 커밋 `feat(files): the main PC relays file lists and routes removals to the PC that copied`.

### Task 4: 화면 (전송 창, 설정 '파일' 탭)

**Files:**
- Create: `rust/crates/mb-app/ui/pending_list.slint` (부품 `PendingList`)
- Modify: `rust/crates/mb-app/ui/transfer.slint`, `rust/crates/mb-app/ui/settings.slint`(page 2 맨 아래)
- Modify: `rust/crates/mb-app/src/windows_view.rs`(`show_transfer`에 목록 읽기·빼기 콜백), `rust/crates/mb-app/src/settings_view.rs`(`SettingsLive`에 `list: Box<dyn Fn() -> Option<ListView>>`, `remove: Box<dyn Fn(Option<&str>, Guid16, i32)>`; 기본값은 None/아무것도 안 함), `rust/crates/mb-app/src/tray_app.rs`(두 곳에 clip의 함수 연결), `rust/crates/mb-app/src/render.rs`(목록 있는 전송 창·파일 탭 그림 추가)

**Interfaces:**
- Consumes: Task 3의 `list_view`, `remove_item`.
- `PendingList` 속성: `summary: string`, `note: string`(예전 판·잠김 안내, 비면 숨김), `rows: [{ name: string, size: string, folder: bool }]`, `more: string`(비면 숨김), `can-remove: bool`, 콜백 `remove(int)`, `max-rows: int`(전송 창 6, 설정 0 = 제한 없음; 넘치면 칸 안 스크롤).
- 줄 모양: `[폴더]` 작은 표시(폴더일 때만), 이름(넘치면 …), 크기, **"빼기" 버튼**(테두리 있는 버튼, 글자 `Theme.danger` 색, 호버 때 배경 강조). `can-remove`가 false면 버튼 대신 "전송 중이라 뺄 수 없어요" 한 번(요약 아래 `note`).
- 문구:
  - 요약: `"{from_label}에서 복사함 · {count}개 · {크기}"`, 이 PC면 `"이 PC에서 복사함 · …"`.
  - 예전 판: `"예전 버전 PC가 복사해서 목록을 볼 수 없어요. 개수와 크기만 보여요."`
  - 더 있음: `"외 {more}개"`
  - 목록 없음(전송 창): 지금 문구 그대로. 설정 탭: `"복사한 파일이 없어요. 파일을 복사(Ctrl+C)하면 여기에 보여요."`
- 크기 표시는 기존 `TransferProgress::size`를 쓴다.

- [ ] **Step 1:** 실패하는 시험: `settings_view`에 `file_tab_shows_the_list_and_remove_calls_back` — `SettingsLive.list`가 항목 2개를 주면 UI 행 2개, `remove(1)` 콜백이 `(owner, id, 1)`로 불림. `windows_view`에 같은 형태의 전송 창 시험(기존 시험 방식대로 창을 만들고 보이지 않게 확인).
- [ ] **Step 2:** `cargo test -p mb-app` → FAIL.
- [ ] **Step 3:** 구현. 1초 타이머(이미 있음)에서 목록도 다시 채운다.
- [ ] **Step 4:** `MB_RENDER_DIR=<scratchpad>/render-list cargo test -p mb-app renders_` 로 그림을 만들고, 어두운·밝은 테마에서 전송 창(목록 3개, 잠김, 예전 판)과 설정 '파일' 탭을 눈으로 확인: 글자 잘림 없음, "빼기" 버튼이 잘 보임. `cargo test -p mb-app` 통과.
- [ ] **Step 5:** 커밋 `feat(files): pending file list in the transfer window and the 파일 tab`.

### Task 5: 속도 메시지 34·35와 설정 키

**Files:**
- Modify: `rust/crates/mb-core/src/protocol/messages.rs`, `codec.rs`, `rust/crates/mb-core/tests/compat_channel.rs`
- Modify: `rust/crates/mb-core/src/config/app_config.rs`

**Interfaces:**
- Produces: `Message::SpeedValues { base_mbps: i32, fast_mbps: i32 }`(34), `Message::SpeedMode { fast: bool }`(35). `AppConfig.file_speed_fast_mbps: i32`(키 `FileSpeedFastMBps`, 기본 0), `AppConfig.speed_hotkey: String`(키 `SpeedHotkey`, 기본 ""), `impl AppConfig { pub fn speed_for(&self, fast: bool) -> i32 }`(fast면 fast 값, 아니면 `file_speed_limit_mbps`).
- 디코더: 두 값이 0..=1000 밖이면 `Invalid`.

- [ ] **Step 1:** 시험: codec `all()`에 두 메시지, `speed_values_out_of_range_is_refused`(1001), config `speed_for_picks_the_mode_value`, 저장·불러오기 왕복에 새 키 두 개, compat 시험에 34·35 추가.
- [ ] **Step 2:** `cargo test -p mb-core` → FAIL.
- [ ] **Step 3:** 구현.
- [ ] **Step 4:** `cargo test -p mb-core` 통과.
- [ ] **Step 5:** 커밋 `feat(speed): messages 34 SpeedValues, 35 SpeedMode; fast speed and speed key in the config`.

### Task 6: 모든 PC가 같은 상태·값 쓰기 (mb-app)

**Files:**
- Modify: `rust/crates/mb-app/src/clipboard_sync.rs`(메시지 받기·보내기, `send_settings`), `rust/crates/mb-app/src/tray_app.rs`(상태 보관, 설정 파일 저장, 알림)

**Interfaces:**
- Consumes: Task 5.
- Produces:
  - `tray_app`의 `fast: Arc<AtomicBool>`(시작 false). 기존 `speed_mbps` 원자값은 항상 `cfg.speed_for(fast)`로 맞춘다(속도를 읽는 쪽은 그대로).
  - `ClipboardSync`에 `pub fn set_speed_mode(&self, fast: bool)`, `pub fn send_speed_values(&self, base: i32, fast: i32)`, 콜백 `on_speed(Box<dyn Fn(SpeedEvent) + Send + Sync>)`, `pub enum SpeedEvent { Mode(bool), Values(i32, i32) }`.
- 규칙:
  - 메인컴: 서브컴퓨터에게서 `SpeedMode`/`SpeedValues`를 받으면 `on_speed`로 알리고(앱이 적용·저장), 모든 새 판 링크에 같은 메시지를 보낸다(보낸 PC 포함, 확인 겸). 자기가 바꿀 때도 모든 새 판 링크에 보낸다.
  - 서브컴퓨터: 메인컴 링크에서 받은 것만 적용(`on_speed`). 자기가 바꿀 때는 메인컴 링크로 보내고, 메인컴과 끊겨 있으면 자기에게만 적용한다.
  - 새 판 서브컴퓨터가 이름을 알린 직후(지금 `PcList`를 보내는 곳) 메인컴은 `SpeedValues`와 `SpeedMode`를 그 링크에 보낸다.
  - 상태나 값이 바뀌어 "내 속도"가 달라지면 모든 링크에 `PeerSpeed`를 다시 보낸다(지금 `send_settings`가 하는 일).
  - 앱(tray_app): `Values`를 받으면 `cfg`의 두 값을 바꾸고 `save(&cfg)`만 한다(서비스 재시작 없음). 설정 창에서 저장한 값이 바뀌었으면 `send_speed_values`. 메인컴과 끊긴 서브컴퓨터가 값을 저장하면 설계의 알림 문구를 띄운다.
- [ ] **Step 1:** 시험(`clipboard_sync` 세 PC 도우미): `receiver_mode_change_reaches_every_pc`, `values_saved_on_a_receiver_reach_every_pc`, `new_receiver_gets_mode_and_values_on_join`, `old_build_link_gets_no_speed_messages`, `disconnected_receiver_applies_locally`, `mode_change_resends_peer_speed`. `tray_app`의 순수 함수로 뺄 수 있는 부분(예: 받은 값을 cfg에 적용) 시험 1개.
- [ ] **Step 2:** `cargo test -p mb-app` → FAIL.
- [ ] **Step 3:** 구현.
- [ ] **Step 4:** `cargo test -p mb-app` 통과.
- [ ] **Step 5:** 커밋 `feat(speed): the main PC keeps one speed mode and two values for every PC`.

### Task 7: 단축키와 스트림덱 버튼

**Files:**
- Modify: `rust/crates/mb-app/src/host.rs`(속도 키: 가두기·빠른 전환 키와 같은 방식, 훅 밖에서 처리), `rust/crates/mb-core/src/streamdeck.rs`(`Press::Speed`, 상태 JSON에 `fast`), `rust/crates/mb-app/src/tray_app.rs`(Press::Speed → `set_speed_mode(!fast)`)
- Modify: `streamdeck/src/actions.ts`, `streamdeck/src/bridge.ts`, `streamdeck/src/view.ts`, `streamdeck/com.haeunga0822.monitor-bridge.sdPlugin/manifest.json`(새 액션 `com.haeunga0822.monitor-bridge.speed`, 이름 "전송 속도", 상태 두 개 "기본"/"빠른 전송"), 플러그인 시험

**Interfaces:**
- `parse_press`: `{"press":"speed"}` → `Press::Speed`.
- 상태 JSON: 지금 키 뒤에 `"fast": true|false`를 붙인다(앞 키 순서 그대로).
- 메인컴 단축키: `speed_hotkey`가 비어 있지 않으면 눌렀을 때 `set_speed_mode(!fast)`.
- [ ] **Step 1:** 시험: `parse_press` 경우, JSON에 `fast`가 끝에 붙고 앞 키 순서 유지, host 시험에서 속도 키가 앱 콜백을 부르고 키가 상대 PC로 새지 않음, 플러그인 `npm test`에 speed 버튼 제목(기본/빠른 전송)과 누르면 `{"press":"speed"}` 전송.
- [ ] **Step 2:** `cargo test --workspace`, `cd streamdeck && npm test` → FAIL.
- [ ] **Step 3:** 구현. 플러그인을 고친 뒤 `cd streamdeck && npm run pack`(본체 `res/`에 넣음).
- [ ] **Step 4:** 위 시험 모두 통과.
- [ ] **Step 5:** 커밋 `feat(speed): speed key on the main PC and a 전송 속도 Stream Deck key`.

### Task 8: 속도 화면 (설정, 전송 창, 트레이)

**Files:**
- Modify: `rust/crates/mb-app/ui/settings.slint`, `src/settings_view.rs`(파일 탭 "기본 속도" + "빠른 전송 속도", 단축키 탭 "전송 속도 바꾸기 키", 키 겹침 검사), `ui/transfer.slint` + `src/windows_view.rs`(`기본 | 빠른 전송` 선택과 지금 속도), `ui/tray_menu.slint` + `src/tray_app.rs`(메뉴 한 줄, 아이콘 설명 "· 빠른 전송"), `src/render.rs`(그림)

**Interfaces:**
- Consumes: Task 6의 `set_speed_mode`, `fast` 상태.
- 문구: 설계 문서 "화면" 그대로. 속도 표시는 0이면 "제한 없음", 아니면 "{n}MB/s".
- 키 겹침: 세 키(가두기, 빠른 전환, 전송 속도) 중 비어 있지 않은 둘이 같으면 "단축키가 겹쳐요. 서로 다른 키로 정해 주세요."
- [ ] **Step 1:** 시험: settings 저장 왕복(두 값, 키), 키 겹침 문구, 트레이 메뉴 문구(`빠른 전송 켜기`/`끄기`), 아이콘 설명.
- [ ] **Step 2:** `cargo test -p mb-app` → FAIL.
- [ ] **Step 3:** 구현.
- [ ] **Step 4:** 그림(어둡게·밝게: 파일 탭, 단축키 탭, 전송 창 두 상태, 트레이 메뉴)을 만들어 눈으로 확인. `cargo test -p mb-app` 통과.
- [ ] **Step 5:** 커밋 `feat(speed): speed settings, transfer window switch, tray item`.

### Task 9: 마무리 확인

- [ ] **Step 1:** `cd rust && cargo test --workspace` 두 번 모두 통과, `dotnet test` "통과!".
- [ ] **Step 2:** `powershell -File rust/scripts/size-check.ps1 -Keep` → `OK <바이트>`(10,485,760 이하).
- [ ] **Step 3:** `docs/superpowers/plans/2026-12-23-multi-pc-checklist.md`에 수동 확인 항목 추가(2대로 확인 가능):
  - 대기 목록: 복사 → 반대편 전송 창에서 목록 보기 → 빼기 → 양쪽 목록이 같이 줄어듦 → 붙여넣으면 남은 것만 옴.
  - 속도: 메인컴 단축키 / 송출컴 스트림덱 / 전송 창에서 바꾸면 양쪽 전송 창과 트레이에 같은 상태, 큰 파일 속도가 바뀜, 서브컴퓨터에서 값 저장 → 메인컴 설정 창에 같은 값, 껐다 켜면 기본.
- [ ] **Step 4:** 커밋 `docs: manual checks for the pending file list and speed modes`.
