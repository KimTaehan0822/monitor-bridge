# Monitor Bridge

[한국어](README.md) | **English** | [日本語](README.ja.md)

A Windows program that lets one keyboard and mouse on your main PC (the gaming PC) also control your sub PC (such as a streaming PC). It is similar to Input Director, but you can **arrange every monitor freely**.

Example: if your desk has `Sub 1 | Main | Sub 2`, the cursor crosses in that order. It feels like one PC with three monitors.

- Mouse and keyboard sharing (main PC → sub PC)
- Shared clipboard (both ways): text, images, files
- Lock key: keep the cursor on the PC it is on (for gaming)
- Quick-switch key: jump to the other PC with one key. A ripple at the landing spot helps you find the cursor
- While connected and the cursor is on the main PC, the sub PC's cursor is hidden (no arrow left on the broadcast). Moving the sub PC's own mouse shows it right away, and hiding can be turned off in the settings
- **Edge assist** from 0.9.0: the cursor also crosses where a monitor sticks out past its neighbor or a small gap is left. It can be turned off
- From 0.9.0 the monitor layout can be zoomed, and arrow keys move a monitor 1 pixel at a time
- From 0.9.0 you can see the copied files and take some out, and switch between two transfer speeds (normal and fast)
- From 0.9.0 up to 3 sub PCs can be connected (**experimental**: still being tested, so problems may occur)
- New settings window from 0.8.0: choose a dark or light theme, and settings are grouped into 연결 (connection), 단축키 (hotkeys), 파일 (files), 이 PC (this PC) and 모니터 배치 (monitor layout)
- Rebuilt in Rust from 0.8.0: the download zip is about 9MB (0.7.0 was about 68MB)

The program's screens are in Korean. Korean labels are shown below as they appear, with their meaning.

## Download

Get `Monitor-Bridge-v<version>.zip` from the [latest release](https://github.com/KimTaehan0822/monitor-bridge/releases/latest) and unzip it. It contains:

- `MonitorBridge.exe`: the program (no installer; the same file on every PC)
- Manual PDFs, one per language
  - `Monitor Bridge 사용설명서.pdf`: Korean
  - `Monitor Bridge Manual (English).pdf`: English
  - `Monitor Bridge 取扱説明書 (日本語).pdf`: Japanese
- `LICENSE.txt`: this program's license (MIT)
- `THIRD-PARTY-NOTICES.txt`: notices for the open source it includes

## Requirements

- Two 64-bit PCs with Windows 10 (22H2) or Windows 11 (one main PC, one sub PC). Connecting 2–3 sub PCs is experimental
- Both PCs on the same router (LAN)
- A keyboard and mouse for the sub PC, only during first setup

Nothing else needs to be installed.

## Quick start

### 1. Plug a keyboard and mouse into the sub PC for now

First setup must be done on the sub PC itself. Until the program runs and connects, the main PC cannot control it. Unplug them when you're done.

### 2. Close programs like Input Director

Running Input Director, Mouse Without Borders, Barrier and similar tools **at the same time tangles the input.** Close or remove them on both PCs.

### 3. Run `MonitorBridge.exe` on both PCs

Put the exe in any folder and run it. The settings window opens the first time.

**On the sub PC:**
1. In **이 PC는** (This PC is), choose **서브컴퓨터** (sub PC).
2. Enter a **비밀번호** (password). The main PC needs the same one.
3. Note the **이 PC의 IP** (this PC's IP) in the **연결** (connection) section (e.g. `192.168.0.10`).
4. In the **이 PC** (this PC) section, turn on **윈도우 로그인 시 관리자 권한으로 자동 실행** (start as administrator at Windows sign-in) and save. Click **Yes** on the admin prompt.
5. When the firewall's **Allow access** window appears, tick **Private networks** and allow.

**On the main PC:**
1. In **이 PC는**, choose **메인컴** (main PC).
2. In the **연결할 PC** (PCs to connect) table, enter the sub PC's IP under **주소** (address). If there is no empty row, click **+ PC 추가** (add PC). You can also click **네트워크에서 찾기** (find on the network) to find sub PCs that are running Monitor Bridge.
3. Enter the same **비밀번호** as the sub PC.
4. Save to connect. When the icon at the right of the taskbar turns **teal**, you're connected. The picture at the top of the settings window also shows a line between the two PCs.

### 4. Arrange the monitors like your desk

Double-click the main PC's tray icon to open settings. In **모니터 배치** (monitor layout) in the list on the left, drag the monitor boxes into the order on your desk and save.

- Grey boxes are main PC monitors; blue boxes are sub PC monitors. With several sub PCs each has its own color, and monitors of a disconnected PC are dashed.
- A box snaps to its neighbor when dragged close. Hold **Alt** while dragging to stop snapping.
- Click a monitor to select it; its position appears below the picture. **Arrow keys** move it 1 pixel, **Shift+arrow keys** 10 pixels.
- The **mouse wheel** zooms, and dragging an empty spot moves the view. Double-click an empty spot to see everything again.
- A red border means monitors overlap. Move one aside.
- **마우스 경계 보정** (edge assist, on by default): pushing where a monitor sticks out, or across a gap, takes the cursor to the nearest spot of the next monitor that way. It never jumps to a monitor that is only diagonal, so place monitors so that their sides, or top and bottom, face each other at least partly. When off, the cursor crosses only where monitors touch.

### 5. Check, then unplug the sub PC's keyboard and mouse

Once the main PC's mouse moves onto the sub PC's screens, you can unplug the sub PC's keyboard and mouse.

### Connecting 3–4 PCs (experimental)

One main PC can connect to up to 3 sub PCs. **This is still being tested, so problems may occur.** With one sub PC everything works as before.

- Set up each sub PC as above and add a row for each one to the main PC's **연결할 PC** table. The password and enhanced security mode must be the same on every PC.
- A key set under **바로 가기 키** (shortcut key) in the table jumps straight to that PC. The quick-switch key goes around in table order.
- Text and images copied on any PC can be pasted on every PC. Files go directly between the PC that copied and the PC that pastes.
- Each PC does one file transfer at a time. A later transfer waits for the earlier one to finish.

## Hotkeys

| Feature | Default key | Description |
| --- | --- | --- |
| Lock (가두기) | `Scroll Lock` | Keeps the cursor on the current PC. Press again to release. While locked the tray icon is orange. The quick-switch key still moves you to the other PC, and the lock carries over to the PC you land on, in both directions. While locked only the quick-switch key moves between PCs, and pressing the lock key again on either PC ends the lock completely |
| Quick switch (빠른 전환) | ``Ctrl + Alt + ` `` | Jumps to the other PC (with 3 or more PCs, in the order of the **연결할 PC** table), at the spot you last left it, with a short ripple there. A ripple on the sub PC briefly shows on the broadcast too |
| Change transfer speed (전송 속도 바꾸기) | None | Switches file transfers between the normal and fast speed, on every PC |
| Per-PC shortcut (바로 가기) | None | Jumps straight to that PC. Set in each row of the **연결할 PC** table |

- **Changing a key**: click a hotkey box in settings. It changes color and shows "새 키를 누르세요" (press a new key). Current hotkeys don't fire meanwhile, so just press the key you want (Esc: cancel).
- **Not using one**: empty the box (**[지우기]** (clear) button, or click it and press Backspace). The feature is off and the key isn't intercepted.
- Locking on the main PC stops this program from watching the keyboard and mouse at all, so games aren't affected.
- Locking on the sub PC keeps the cursor on its monitors. It then follows **the sub PC's Windows display arrangement**, so you can move between sub PC monitors even if a main PC monitor sits between them on your desk.
- While you drag on the sub PC (a mouse button held), the cursor also follows the sub PC's Windows display arrangement, so you can drag a window straight between sub PC monitors. Releasing the button goes back to the desk layout.
- While not connected, the program doesn't touch any key or mouse input, hotkeys included. Other programs using the same keys keep working.

### Stream Deck plugin

On the PC your Stream Deck is connected to (usually the sub PC), turn on **스트림덱 플러그인 설치** (Install Stream Deck plugin) in the settings window and save. Monitor Bridge installs a plugin into the Stream Deck app, so no hotkey has to be set up.

- **The Stream Deck app restarts**: when you turn it on or off and save, the Stream Deck app closes for a moment and starts again so the plugin can change. Finish any edits in the Stream Deck app first.
- In the Stream Deck app's action list, drag **가두기** (lock), **빠른 전환** (quick switch), **PC로 이동** (go to PC) and **전송 속도** (transfer speed) from the **Monitor Bridge** category onto keys. Lock and quick switch work exactly like pressing the hotkeys on the main PC.
- **PC로 이동** jumps to the PC chosen in the key's settings. **전송 속도** switches between normal and fast. Both are new in 0.9.0.
- The **lock** key has two states: "풀림" (unlocked) and "가둠" (locked, orange padlock). Locking on either PC shows "가둠".
- The **quick switch** key has two states, on the main PC and on a sub PC, and shows the name of the PC the mouse is on. While the cursor is locked, an orange padlock appears at the bottom right of its image.
- **Changing each state's image and name**: select the key in the Stream Deck app and states 1 and 2 appear in the settings below. You can set an image and title for each state.
- **Note**: if you set your own image for a state, that key no longer shows the quick switch key's padlock or the grey picture while disconnected. Stream Deck does not let plugins draw over an image the user chose. Going back to the original image brings them back.
- All keys turn grey while Monitor Bridge is not running or the two PCs are not connected.
- Changing the hotkeys on the main PC needs no change on the Stream Deck.
- Turning it off and saving removes only this plugin. Other plugins and Stream Deck settings stay as they are.
- After you update Monitor Bridge, its first start updates the plugin to the same version, and the Stream Deck app restarts once then too.
- The lock state and mouse position on the keys need version 0.5.0 or later on both PCs. With an older main PC the keys still work but always show "lock off, main PC".

### Using the hotkeys from a Stream Deck

You can also use hotkeys instead of the plugin. Pressing the lock or quick-switch key from a Stream Deck connected to the sub PC (or the sub PC's keyboard) works exactly like pressing it on the main PC. Put the same key as in the main PC's settings into a Stream Deck **Hotkey** action.

- **When assigning the key**: while Monitor Bridge runs it intercepts this key, so the Stream Deck hotkey box doesn't register it.
- To assign it, **exit** Monitor Bridge from the sub PC's tray for a moment, then type the key with a keyboard plugged into the sub PC or the On-Screen Keyboard (search "On-Screen Keyboard" in the Start menu). Start Monitor Bridge again afterwards.
- If you change a hotkey in the main PC's settings, change the Stream Deck key too.

## Moving files

1. Copy files or folders (Ctrl+C) on the sending PC. **Copying alone sends nothing.** It only tells the other PC what you copied.
2. On the receiving PC, **right-click** an empty spot in the target folder (or the desktop) in Explorer.
   - On Windows 11, click **Show more options**, or use **Shift+right-click** from the start.
3. Click **Monitor Bridge: 상대 PC에서 복사한 파일 여기에 붙여넣기** (paste files copied on the other PC here).
4. A window by the cursor asks "이 폴더로 가져올까요?" (bring them into this folder?). Click **[가져오기]** (bring). The transfer starts then.
5. A notice appears when it starts. **Click the tray icon or the notice** to open the progress window (progress, time left, cancel button). It never opens by itself, so it won't appear on the broadcast.
6. When done, a "다 받았어요" (received) notice appears; click it to open the folder.

- **List of copied files**: the progress window and the **파일** (files) tab in settings show what will be sent. **빼기** (take out) removes an item from this transfer only, on every PC's list. The original file stays. Items cannot be taken out during a transfer.
- Normal Ctrl+V pasting is untouched.
- Existing names are never overwritten; the copy is saved as `name (2)`.
- **Cancel**: click **[전송 취소]** in the progress window or **파일 전송 취소** in the tray menu. Either PC stops both sides. Partly received files are deleted automatically; **the sender's original files are never deleted or changed.**
- **Copy limit**: 500MB by default, up to 100,000MB. You can send **up to the smaller of the two PCs' limits.** When they differ, settings show a red warning and the tray menu shows both limits.
- **Transfer speed**: files are sent at up to **30MB/s** by default. A file filling the network cable can push back the sub PC's broadcast upload and drop the stream. Change it in **기본 속도** (normal speed) on the **파일** tab in settings (up to 1,000MB/s); **0 means no limit**. The **smaller of the two PCs' values** is used (0 counts as the largest, since it means no limit), and a change saved mid-transfer applies right away.
- **Fast transfer**: set a separate **빠른 전송 속도** (fast speed; 0 by default, no limit) and switch to it from the progress window, tray menu, hotkey or Stream Deck key. Handy for big files after a stream. Both speeds and the current mode apply to every PC, and Monitor Bridge always starts at the normal speed.

### Speed guide

<details><summary>Show</summary>

- 1MB/s is 8Mbps in internet-speed terms.
- 1 Gigabit (1000Mbps) network: up to about 110MB/s. The router, the cables and both PCs' network cards must all support 1 Gigabit.
- 100 Megabit (100Mbps) network: up to about 11MB/s. If any one of those three is 100 Megabit, the whole link runs at 100 Megabit.
- Wi-Fi speed goes up and down.
- Broadcast upload: at FHD 8000kbps, about 4GB per hour (rounded up for headroom), or about 1.1MB/s. The cable needs room left over so the stream doesn't drop.

| Situation | Suggested value |
| --- | --- |
| Streaming on a network that supports 1 Gigabit (1000Mbps) (router, cables and both PCs' network cards all support 1 Gigabit) | 30MB/s (default) |
| 100 Megabit network (any one part at 100 Megabit), Wi-Fi, or not sure | 5–10MB/s |
| Not streaming | 0 (no limit) |

</details>

## Settings

| Item | Default | Meaning |
| --- | --- | --- |
| 이 PC는 (This PC is) | | 메인컴 (main PC, has the keyboard and mouse) or 서브컴퓨터 (sub PC) |
| 이 PC 이름 (this PC's name) | 메인컴 / 서브컴퓨터 | The name shown in the connection picture and on the other PCs |
| 연결할 PC (PCs to connect) | | Main PC only. Each sub PC's name, address (the IP shown in its settings) and shortcut key. Two or more is experimental |
| 포트 / 파일 전송 포트 (port / file transfer port) | 24850 / automatic (24851) | The file transfer port is for files sent directly between sub PCs. If you change it, enter the same number on every sub PC |
| 비밀번호 (password) | | Same on every PC. Used to encrypt the connection. Tick **보기** (show) next to it to see the text |
| 향상된 보안 모드 (enhanced security mode) | Off | Every PC must have it on to connect. Stores the password encrypted and requires 8+ characters. The sub PC blocks an address for 3 minutes after 5 wrong passwords |
| 이 PC 커서 숨기기 (hide this PC's cursor) | On | Sub PC only. Off = never hide the sub PC's cursor. Even when on, moving the sub PC's own mouse shows it right away |
| Lock key / quick-switch key | `Scroll Lock` / ``Ctrl+Alt+` `` | Main PC only. Leave empty to turn the feature off |
| Start locked | Off | Main PC only. When on, the cursor lock turns on as soon as Monitor Bridge starts (auto start too). Saving settings does not lock it |
| File copy limit | 500MB | Up to 100,000MB. The smaller of the two PCs applies |
| 기본 속도 / 빠른 전송 속도 (normal / fast speed) | 30MB/s / 0 | Up to 1,000. 0 = no limit. A change on any PC applies to every PC. **속도 기준 보기** (show speed guide) opens the guide |
| Install Stream Deck plugin | Off | Installs the Monitor Bridge keys into the Stream Deck app. Turning it on or off and saving restarts the Stream Deck app for a moment |
| Auto start | | Starts at Windows sign-in. Sub PC as administrator |
| 사용자 계정 컨트롤 창도 메인컴에서 조작 (control UAC prompts from the main PC) | Off | Sub PC only. Lets the main PC's mouse and keyboard click admin prompts (UAC) on the sub PC. See **Controlling UAC prompts** below |
| 테마 (theme) | 어둡게 (dark) | Colors of the settings window and the small windows: 어둡게 (dark), 밝게 (light), 윈도우 따라 (follow Windows' app mode) |
| 마우스 경계 보정 (edge assist) | On | Main PC only (**모니터 배치** tab). The cursor also crosses where a monitor sticks out or a gap is left |
| 모니터 배치 (monitor layout) | | Main PC only. Match your desk |

The connection uses TCP port `24850`. **네트워크에서 찾기** uses UDP `24850`, and files between sub PCs use TCP `24851`. The **종료** (exit) button at the bottom left of the settings window closes Monitor Bridge without saving.

### Controlling UAC prompts

Windows protects the admin prompt, so even a program running as administrator cannot send input to it. With this setting on, a small helper running as SYSTEM types the input instead, only while a prompt is open.

- Turning it on registers the service `MonitorBridgeUac` and puts the helper in `C:\Program Files\Monitor Bridge`. The helper runs only while Monitor Bridge runs as administrator on the sub PC, and it stops when Monitor Bridge stops.
- If Monitor Bridge is not running as administrator, an admin prompt appears once when you turn it on. The main PC cannot click that one yet: click **Yes** with a mouse plugged into the sub PC.
- **Caution:** with it on, whoever uses the main PC can click **Yes** on the sub PC's admin prompts. Leave it off if you share the main PC.
- **Turn this setting off before you delete Monitor Bridge.** Turning it off removes the service and the helper file.

## Tray icon

| Color / menu | Meaning |
| --- | --- |
| Teal | Connected |
| Grey | Not connected |
| Orange with a padlock | Lock on |
| Status line at the top of the menu | Connected, waiting for a connection, or cursor locked. The dot has the icon's color |
| `버전 · 한도 · 속도` line | This PC's Monitor Bridge version, file copy limit and transfer speed. When the two PCs differ, it splits into lines with both values |
| 권한: 관리자 아님 (not admin) line / 관리자 권한으로 다시 켜기 (restart as admin) | Shown only without admin rights. Click it, choose "Yes" in the Windows prompt, and Monitor Bridge restarts as admin |
| 파일 전송 보기 / 파일 전송 취소 | Open the progress window / stop the transfer |
| 빠른 전송 켜기 / 끄기 | Switch file transfers to the fast speed / back to normal |
| 설정 / 종료 | Open settings / exit Monitor Bridge |

The menu closes when you click outside it or switch to another window. Double-clicking the tray icon opens settings directly.

## Troubleshooting

| Symptom | Cause | What to do |
| --- | --- | --- |
| Won't connect (grey icon) | Program not running on the sub PC, firewall, IP changed | Check it runs on the sub PC → allow MonitorBridge under "Windows Defender Firewall → Allow an app" (or open TCP 24850) → recheck the sub PC's IP (reserve it in your router) |
| "비밀번호가 달라서 연결하지 못했어요" (password mismatch) | Passwords differ | Enter the same password on both PCs |
| "두 PC의 Monitor Bridge 버전이 달라요" (versions differ) | Only one PC was updated | Keyboard and mouse keep working. Put both PCs on the same version |
| Can't use the sub PC's sign-in screen | The program starts after sign-in | Turn on auto sign-in on the sub PC, or plug in a keyboard just to sign in |
| Installer/uninstaller windows or programs like OBS ignore input | That program runs as administrator but Monitor Bridge on the sub PC does not (for example, started by double-clicking the exe). A notice appears at start and settings show a red note | Turn on **관리자 권한으로 자동 실행** on the sub PC and restart the PC, or right-click the exe → **Run as administrator** |
| Lock/quick-switch keys and cursor moves do nothing in a game (only after Alt+Tab) | Monitor Bridge on the main PC runs without admin rights. A notice appears at start and the tray menu and settings show it | Click **관리자 권한으로 다시 켜기** (restart as admin) in the notice, tray menu or settings. To do it every time, turn on auto start |
| No cursor on the sub PC when no mouse is plugged into it (control still works) | Windows draws no cursor while no mouse is connected | From 0.6.0 Monitor Bridge on the sub PC turns on Windows **Mouse Keys** then, so the cursor shows. It is turned back off when a mouse is plugged in again or the app exits. With Num Lock on, the numpad still types numbers |
| After updating, Windows still starts the old version | Auto start runs the exe in the old folder (each version unzips to a differently named folder) | From 0.6.1 starting the new exe moves auto start to it. Without admin rights a notice appears; press **저장** (save) in settings to move it |
| "두 PC가 직접 연결되지 않아요" (the two PCs cannot connect directly) | A firewall blocks files between sub PCs | Allow MonitorBridge in the firewall on both sub PCs (or open TCP 24851) |
| The cursor does not cross to the next monitor | The two monitors are only diagonal, or edge assist is off | In **모니터 배치**, move them so that their sides, or top and bottom, face each other at least partly, and turn on **마우스 경계 보정** |
| Right-click item missing | Windows 11's new menu, or the program never ran | **Show more options** or Shift+right-click; run Monitor Bridge once |
| "Monitor Bridge가 실행 중이 아니에요" (not running) | Off on that PC | Start it on that PC first |
| File copy fails | Over the limit, not enough free space | Check both limits. Files are first written to a hidden folder (`.MonitorBridge-받는중`) inside the target folder, so that drive needs the space |
| Received files couldn't be moved into the folder | Antivirus etc. holds the file | Nothing is deleted; the files stay in the hidden folder named in the notice |
| Sub PC cursor is invisible | Normal while connected | Move the sub PC's own mouse and it shows right away; it also shows when the main PC's cursor moves over. To stop hiding it, turn off **이 PC 커서 숨기기** in the settings |
| "향상된 보안 모드를 켜 주세요" (turn on enhanced security mode) | Only one PC has enhanced security mode on | Turn it on, or off, on both PCs |
| "비밀번호가 5번 틀려서 3분 동안 연결을 막았어요" (blocked for 3 minutes) | Wrong password 5 times in enhanced security mode | Make the passwords match, then wait 3 minutes |
| "저장된 비밀번호를 이 PC에서 열 수 없어요" (saved password can't be opened) | A config saved in enhanced security mode was moved from another PC or Windows account | Enter the password again in the settings |
| The mouse freezes when an admin prompt (UAC) opens on the sub PC | Windows protects that prompt, so input does not reach it even when Monitor Bridge runs as administrator | Turn on **사용자 계정 컨트롤 창도 메인컴에서 조작** on the sub PC. Monitor Bridge there must run as administrator |
| Keys act stuck after Ctrl+Alt+Del | Key releases can't be seen on that screen | Press and release Ctrl and Alt once |

If something goes wrong, check `%AppData%\MonitorBridge\log.txt`. Settings are saved in `config.json` in the same folder.

## Not supported

- The Ctrl+Alt+Del screen, the sign-in screen, the lock screen (UAC prompts work once you turn on the setting)
- Gaming while the cursor is on the sub PC (game on the main PC with the lock key on)
- Five or more PCs (up to 3 sub PCs; 2 or more is experimental)
- Connecting outside the same router (LAN)

## Updating

1. Exit Monitor Bridge from the tray on both PCs.
2. Overwrite `MonitorBridge.exe` on both PCs with the new file, in the same place, so the firewall rule and auto start stay. If you unzip it to another folder instead, from 0.6.1 the new exe moves auto start to itself when it starts (without admin rights a notice appears; press save in settings).
3. Start it again, sub PC first, then main PC.

Updating from 0.8.0 to 0.9.0 keeps your settings (password, monitor layout, hotkeys), auto start, the right-click menu and the Stream Deck plugin. Mixing 0.8.0 and 0.9.0 still gives you keyboard and mouse, copy and paste, and file moving with the main PC. The list of copied files and the shared transfer speed need 0.9.0 on every PC.

Different versions keep the keyboard and mouse connected, but some new features may not work, so keep both PCs on the same version.

## Building

Needs Rust (stable) and the .NET SDK (used to build the UAC helper).

```bash
cd rust
cargo test --workspace
cargo build --release                         # rust/target/release/MonitorBridge.exe
node ../docs/manual/make-pdf.mjs              # manual PDFs (needs Edge, Noto Sans KR/JP)
```

If you changed the Stream Deck plugin (`streamdeck/` folder), first run `cd streamdeck; npm install; npm test; npm run pack` with Node.js 20 or later. The packed plugin is copied to `rust/crates/mb-app/res/` and built into the exe.

## Notices

This program is released under the MIT license (see `LICENSE`). Notices for the Rust libraries, the Slint UI toolkit, the Pretendard font and the Stream Deck plugin libraries bundled in the exe are in `THIRD-PARTY-NOTICES.txt`. Input Director, Mouse Without Borders and Barrier belong to their developers; this is an unofficial project unrelated to them.

<a href="https://slint.dev"><picture><source media="(prefers-color-scheme: dark)" srcset="https://raw.githubusercontent.com/slint-ui/slint/master/logo/MadeWithSlint-logo-light.svg"><img src="https://raw.githubusercontent.com/slint-ui/slint/master/logo/MadeWithSlint-logo-dark.svg" alt="Made with Slint" height="48"></picture></a>
