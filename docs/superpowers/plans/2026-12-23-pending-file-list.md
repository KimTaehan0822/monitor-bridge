# 대기 중인 파일 목록 구현 계획

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 복사한 파일 목록을 모든 PC의 전송 창과 설정 '파일' 탭에서 보고, 항목을 빼면 모든 PC에서 같이 빠지게 한다.

**Architecture:** 복사한 PC가 `FileListOffer` 바로 뒤에 `FileListItems`(32)를 보낸다. 메인컴은 `RelayedOffer`처럼 다른 새 판 서브컴퓨터에게 전한다. 빼기는 `FileListRemove`(33)로 복사한 PC에 가고(필요하면 메인컴이 전함), 복사한 PC는 남은 경로로 `offer()`를 다시 불러 새 목록을 보낸다. 화면은 1초마다 `FileTransfer::list_view()`를 읽는다.

**Tech Stack:** Rust 작업 공간 `rust/` (mb-core, mb-app), Slint 1.19, C# CompatPeer(호환 시험).

**Spec:** `docs/superpowers/specs/2026-12-23-pending-file-list-design.md`

## Global Constraints
- 화면에 보이는 문구는 모두 한국어. 용어는 `메인컴`/`서브컴퓨터`.
- 목록 창은 사용자가 직접 열 때만 뜬다. 복사로 저절로 열리는 창은 없다(메인컴 화면은 방송).
- 예전 판(C# 0.7.0, Rust 0.8.0)과 섞어도 연결·키보드·마우스·지금의 파일 전송이 그대로 돼야 한다.
- 항목은 200개까지 보낸다(`MAX_ITEMS = 200`), 나머지는 `more`. 디코더는 200개 넘는 목록을 거부한다.
- 빼기는 목록에서만 뺀다. 원래 파일을 지우는 코드는 없다.
- 입력 훅 경로에 잠금·할당을 더하지 않는다. 네트워크 입출력이나 UI 호출 중에 잠금을 잡지 않는다.
- 커밋: `git -c user.email=37567425+KimTaehan0822@users.noreply.github.com commit ...`, 메시지 끝에 `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.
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

### Task 5: 마무리 확인

- [ ] **Step 1:** `cd rust && cargo test --workspace` 두 번 모두 통과, `dotnet test` "통과!".
- [ ] **Step 2:** `powershell -File rust/scripts/size-check.ps1 -Keep` → `OK <바이트>`(10,485,760 이하).
- [ ] **Step 3:** `docs/superpowers/plans/2026-12-23-multi-pc-checklist.md`에 "대기 중인 파일 목록" 수동 확인 항목 추가(2대로 확인 가능: 복사 → 반대편 전송 창에서 목록 보기 → 빼기 → 양쪽 목록이 같이 줄어듦 → 붙여넣으면 남은 것만 옴).
- [ ] **Step 4:** 커밋 `docs(files): manual check for the pending file list`.
