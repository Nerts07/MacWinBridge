# MacWinBridge

A MacBook and a Windows laptop side by side, used like one computer. Push the pointer off the edge of one screen and it shows up on the other, with the keyboard following along. The Mac's sound plays on Windows, and whatever you copy on one laptop can be pasted on the other.

It's written in Rust and runs from the tray. The command is `bridge`.

- **Mouse and keyboard, both ways.** Use either laptop's mouse, trackpad or keyboard to control either screen.
- **Mac sound on Windows.** The Mac's speakers go quiet while it plays. Windows sound never goes to the Mac.
- **Shared clipboard.** Text, files and whole folders. There's no size limit on files.
- **Encrypted.** Only the two laptops you paired can talk to each other, and none of it touches the internet.

## Status

Version 0.3.1 is young, so here is where it stands. The Windows side is tested, including Explorer pasting a 4.4 GB file. The Mac app builds and pairs on a real MacBook. Controlling Windows from the Mac and pasting into Finder have only been tested against a simulated Mac so far. If something breaks there, please open an issue with the output of `bridge doctor`.

## What you need

- Windows 10 or 11
- macOS 14.4 or later
- [Rust](https://rustup.rs) on both laptops
- Apple's command line tools on the Mac: `xcode-select --install`
- A network where the two laptops can reach each other. Office and guest Wi-Fi often block that, and then [Windows can be the network](docs/TROUBLESHOOTING.md#let-the-mac-join-windows-directly).

## Install

Each laptop builds its own copy. The first build takes a few minutes.

**Windows**, in PowerShell:

```powershell
git clone https://github.com/Nerts07/MacWinBridge.git
cd MacWinBridge
powershell -ExecutionPolicy Bypass -File scripts\install.ps1
```

**Mac**, in Terminal:

```sh
git clone https://github.com/Nerts07/MacWinBridge.git
cd MacWinBridge
sh scripts/install.sh
```

Both scripts put `bridge` on your PATH, start it, and turn on start at login.

No GitHub access on the Mac? Run `scripts\pack.ps1` on Windows, carry `bridge-source.tar.gz` over on a USB stick, and unpack it there:

```sh
mkdir -p bridge && tar -xzf bridge-source.tar.gz -C bridge && cd bridge
sh scripts/install.sh
```

### Pair the laptops

You do this once. Open a new terminal on each laptop first, so that `bridge` is found.

1. On the Mac, run `bridge pair`. It prints a line with a code and an address.
2. Type that line on Windows. The code works once and expires after five minutes.
3. Say yes when macOS asks for permissions.
4. Run `bridge doctor` on both laptops. It checks everything and tells you how to fix what's missing.

These are the permissions macOS asks for:

| Permission | What it's for |
|---|---|
| Accessibility | mouse and keyboard, in both directions |
| System Audio Recording | sending the Mac's sound |
| Local Network | reaching the Windows laptop |
| Files and Folders, Finder | asked later, the first time you copy files |

macOS may also ask for Input Monitoring. Allow that too.

## Using it

Bridge assumes the Mac sits to the right of the Windows laptop. Push the pointer over the right edge of the Windows screen to reach the Mac, and over the Mac's left edge to reach Windows. If your Mac is on the other side, run `bridge side left`.

There's a hotkey as well: **Ctrl+Alt+B** on the Windows keyboard, **Control+Option+B** on the Mac's.

You can close the terminal whenever you like. Bridge stays in the tray (the menu bar on the Mac), and typing `bridge` opens the live view again.

| Command | What it does |
|---|---|
| `bridge` | opens the live view, starting Bridge if needed |
| `bridge side left` | says where the Mac sits: `left`, `right`, `top` or `bottom` |
| `bridge switch` | jumps to the other laptop |
| `bridge audio off` | Mac sound on Windows: `on`, `off`, or a volume such as `60` |
| `bridge clipboard off` | shared clipboard: `on` or `off` |
| `bridge paste` | copies the other laptop's files into the current folder |
| `bridge cancel` | stops copying files |
| `bridge pause`, `bridge resume` | disconnects for a while |
| `bridge autostart off` | start at login: `on` or `off` |
| `bridge status` | shows what's going on |
| `bridge doctor` | finds problems and explains the fix |
| `bridge pair`, `bridge unpair` | connects to, or forgets, the other laptop |
| `bridge stop` | quits completely |

### Copying files

Press **Ctrl+C** on some files, switch laptops, and press **Ctrl+V** in the folder where you want them. On the Mac's own keyboard it's Cmd+C and Cmd+V.

Big files start travelling when you paste. Anything up to 64 MB is fetched as soon as you switch, so it pastes instantly and into any program. If the Wi-Fi drops in the middle of a copy, it carries on where it stopped: Explorer waits up to a minute for that, the Mac and `bridge paste` up to ten. While you're controlling the other laptop or listening to its sound, copying slows down when it would get in the way.

On Windows you get Explorer's usual progress window. The Mac shows progress in the menu bar, and the file appears in the folder once it's complete.

One catch on the Mac: right-click > Paste in Finder doesn't know about big files that are still on Windows. Press Ctrl+V or Cmd+V for those, or pick **Paste files from Windows** in Bridge's menu.

Existing files are safe. The Mac keeps both versions and Explorer asks.

### Shortcuts

Your habits come with you. Both Ctrl and the left Alt act as Command on the Mac, so Ctrl+C copies and Alt+Tab switches apps. The keys on a Windows keyboard turn into these on the Mac:

| You press | The Mac gets | Example |
|---|---|---|
| Ctrl | Cmd | Ctrl+C and Ctrl+V copy and paste |
| Alt (left) | Cmd | Alt+Tab switches apps, Alt+Q quits one |
| Win | Control | Win+arrow changes the desktop |
| Alt (right) | Option | for special characters and Option shortcuts |

And the keys on a Mac keyboard turn into these on Windows:

| You press | Windows gets | Example |
|---|---|---|
| Cmd | Ctrl | Cmd+C and Cmd+V copy and paste |
| Control | Win | Control opens the Start menu |
| Option | Alt | Option+Tab switches programs |

Volume keys always change the volume on Windows, since that's where the sound comes out. Play, next and previous go to the laptop you're controlling.

## Settings

The commands cover nearly everything. A few extras live in `.bridge/config.toml` in your user folder. If the file isn't there yet, change any setting with a command and it will be. Run `bridge stop` before you edit it and `bridge` afterwards.

| Setting | Default | What it does |
|---|---|---|
| `shortcuts` | `"ctrl-is-cmd"` | set it to `"mac-position"` for keys where a Mac has them: Alt is Cmd, Win is Option, Ctrl is Control (Ctrl+C then no longer copies) |
| `mouse_speed`, `scroll_speed` | `1.0` | speed on the other laptop |
| `corner` | `40` | pixels at the ends of the edge that never switch, so you can still hit buttons in the corners |
| `max_audio_delay_ms` | `150` | how much sound to buffer at most when the Wi-Fi is bad (Windows) |
| `mute_mac` | `true` | silences the Mac's speakers while Windows plays (Mac) |
| `fetch_ahead_mb` | `64` | files up to this size are fetched when you switch |
| `port` | `47800` | has to match on both laptops |

`shortcuts`, the two speeds and `corner` count on the laptop whose mouse and keyboard you're using.

## Updating

Run this in the project folder on both laptops, then the install script again:

```sh
git pull
```

You stay paired. The Mac will ask for its permissions again, because macOS ties them to the exact build and Bridge isn't signed with a paid Apple developer account.

## Help and background

- [Troubleshooting](docs/TROUBLESHOOTING.md) covers pairing problems, missing permissions, stuttering sound and uninstalling.
- [How it works](docs/HOW-IT-WORKS.md) explains the encryption, what others on your network can see, and the source code.
