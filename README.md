# MacWinBridge

A MacBook and a Windows laptop side by side, used like one computer. Push the pointer off the edge of one screen and it shows up on the other, with the keyboard following along. The Mac's sound plays on Windows, and whatever you copy on one laptop can be pasted on the other.

It's written in Rust and runs from the tray. The command is `bridge`.

- **Mouse and keyboard, both ways.** Use either laptop's mouse, trackpad or keyboard to control either screen.
- **Mac sound on Windows.** The Mac's speakers go quiet while it plays. Windows sound never goes to the Mac.
- **Shared clipboard.** Text, screenshots, files and whole folders. There's no size limit on files.
- **Encrypted.** Only the two laptops you paired can talk to each other, and none of it touches the internet.

## Status

Version 0.4.2 is young, so here is where it stands. The Windows side is tested, including Explorer pasting a 4.4 GB file. The Mac app builds and pairs on a real MacBook. Controlling Windows from the Mac and pasting into Finder have only been tested against a simulated Mac so far. If something breaks there, please open an issue with the output of `bridge doctor`.

## What you need

- Windows 10 or 11 (64-bit)
- macOS 14.4 or later, on Apple Silicon or Intel
- A network where the two laptops can reach each other. Office and guest Wi-Fi often block that, and then [Windows can be the network](docs/TROUBLESHOOTING.md#let-the-mac-join-windows-directly).

## Install

Get both files from the [latest release](https://github.com/Nerts07/MacWinBridge/releases/latest). Use the same version on both laptops.

**Windows.** Unzip `Bridge-...-windows-x64.zip` and double-click `install.cmd`. It needs no administrator rights. Bridge isn't signed yet, so Windows may warn about an unknown publisher. Choose "More info", then "Run anyway".

**Mac.** Unzip `Bridge-...-mac.zip` in Downloads, open Terminal and run:

```sh
sh ~/Downloads/Bridge-*-mac/install.sh
```

Please don't double-click `Bridge.app`. macOS refuses to open downloaded apps that aren't signed with a paid Apple developer account. The script removes the download mark from Bridge.app and installs it for you.

Both installers put `bridge` on your PATH, start it, and turn on start at login. If you'd rather compile it yourself, see [Build from source](#build-from-source).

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

Moved across by hand, the pointer comes in at the edge you pushed it over, at the same height. With the hotkey or `bridge switch`, it's where you left it on Windows, and in the middle of the screen on the Mac.

Close the MacBook, put it to sleep or shut it down, and Bridge sleeps too: your mouse comes back, the sound stops and the connection closes. It picks up again a few seconds after the Mac wakes.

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

### Screenshots

Copy a picture or take a screenshot to the clipboard, switch laptops and paste. On Windows, **Win+Shift+S** copies the part of the screen you select. On the Mac, add Control to the usual shortcut: **Control+Command+Shift+4**. Without Control, the Mac saves a file on the desktop and copies nothing.

### Copying files

Copy some files the way you always do on that laptop, switch to the other one, and paste them into a folder there. Windows wants Ctrl+C and Ctrl+V. The Mac wants Command, which is Alt on a Windows keyboard: Alt+C and Alt+V.

Big files start travelling when you paste. Anything up to 64 MB is fetched as soon as you switch, so it pastes instantly and into any program. If the Wi-Fi drops in the middle of a copy, it carries on where it stopped: Explorer waits up to a minute for that, the Mac and `bridge paste` up to ten. While you're controlling the other laptop or listening to its sound, copying slows down when it would get in the way.

On Windows you get Explorer's usual progress window. The Mac shows progress in the menu bar, and the file appears in the folder once it's complete.

One catch on the Mac: right-click > Paste in Finder doesn't know about big files that are still on Windows. Press Command+V (Alt+V on a Windows keyboard) for those, or pick **Paste files from Windows** in Bridge's menu.

Existing files are safe. The Mac keeps both versions and Explorer asks.

### Shortcuts

Each key does what its position on the other keyboard says, in both directions:

| Windows keyboard | Mac keyboard | Example |
|---|---|---|
| Ctrl | Control | Ctrl+C on Windows, Control+C in a Mac terminal |
| Win | Option | Win+arrow jumps a word on the Mac |
| Alt | Command | Alt+Tab switches apps, Alt+C and Alt+V copy and paste on the Mac |

So on the Mac you use Alt for everything a Mac does with Command.

One thing is different on the Mac's keyboard. While it controls Windows, Command does what you'd expect from it: Command+C, Command+V, Command+Z and the others work as Ctrl does, and Command+Tab switches programs. Control works as Ctrl too.

Volume keys always change the volume on Windows, since that's where the sound comes out. Play, next and previous go to the laptop you're controlling.

## Settings

The commands cover nearly everything. A few extras live in `.bridge/config.toml` in your user folder. If the file isn't there yet, change any setting with a command and it will be. Run `bridge stop` before you edit it and `bridge` afterwards.

| Setting | Default | What it does |
|---|---|---|
| `mouse_speed`, `scroll_speed` | `1.0` | speed on the other laptop |
| `corner` | `40` | pixels at the ends of the edge that never switch, so you can still hit buttons in the corners |
| `max_audio_delay_ms` | `150` | how much sound to buffer at most when the Wi-Fi is bad (Windows) |
| `mute_mac` | `true` | silences the Mac's speakers while Windows plays (Mac) |
| `fetch_ahead_mb` | `64` | files up to this size are fetched when you switch |
| `port` | `47800` | has to match on both laptops |

The two speeds and `corner` count on the laptop whose mouse and keyboard you're using.

## Updating

Download the new version and install it over the old one, on both laptops. You stay paired. The Mac will ask for its permissions again, because macOS ties them to the exact build.

## Build from source

You need [Rust](https://rustup.rs) on both laptops, and Apple's command line tools on the Mac (`xcode-select --install`).

```sh
git clone https://github.com/Nerts07/MacWinBridge.git
cd MacWinBridge
```

Then build and install in one step. On Windows:

```powershell
powershell -ExecutionPolicy Bypass -File scripts\install.ps1
```

On the Mac:

```sh
sh scripts/install.sh
```

To update later, run `git pull` and the same script again.

`scripts\release.ps1` and `scripts/release.sh` make the files for a release and put them in `dist`. If one of the laptops can't reach GitHub, pack the project on the other one with `scripts\pack.ps1` (Windows) or `sh scripts/pack.sh` (Mac). That makes `bridge-source.tar.gz` with everything in it. Carry it over on a USB stick, unpack it, and run the same scripts there:

```sh
mkdir -p bridge && tar -xzf bridge-source.tar.gz -C bridge && cd bridge
```

## Help and background

- [Troubleshooting](docs/TROUBLESHOOTING.md) covers pairing problems, missing permissions, stuttering sound and uninstalling.
- [How it works](docs/HOW-IT-WORKS.md) explains the encryption, what others on your network can see, and the source code.

## License

[MIT](LICENSE). The open-source libraries inside Bridge have their own licenses, listed in [THIRD-PARTY.txt](THIRD-PARTY.txt).
