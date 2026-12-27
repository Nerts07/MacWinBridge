# How it works

```
 Windows                                               Mac
 input hooks ------------- mouse, keys --------------> acts as mouse and keyboard
 acts as mouse and keyboard <------- mouse, keys ----- event tap
 clipboard <-------------- text, files --------------> clipboard
 speakers <- jitter buffer <------- sound ------------ audio tap
```

Input, sound and copied text share one encrypted UDP connection. Files get an encrypted TCP connection of their own.

A background process does all the work on each laptop. The commands you type and the live view only talk to that process, over a channel that belongs to your user account.

## Privacy

| Question | Answer |
|---|---|
| Can others on the network read it? | No. Everything is encrypted with the Noise protocol, built the same way as WireGuard (`IKpsk2`, Curve25519, ChaCha20-Poly1305, BLAKE2s). Each connection gets new keys. |
| Can someone else control my laptops? | No. Pairing gives each laptop the other's key, and packets from anyone else are dropped. |
| Can others tell that Bridge is running? | The Mac announces nothing. It doesn't answer strangers, wrong codes, replayed recordings or altered packets. |
| What does the router see? | Encrypted packets between two laptops, how many and when. It can't see what's inside. |
| Does anything go to the internet? | No. Bridge only uses private addresses, on real network adapters and the Windows hotspot. VPN adapters are ignored. |
| How safe is the pairing code? | It has 80 random bits, works once and expires after five minutes. Even a recording of the pairing doesn't make it guessable. |
| Where are the keys stored? | In `.bridge/identity.json`. Windows encrypts it for your account. On the Mac only your account can read it, and FileVault protects it while the Mac is off. |
| When do copied text and pictures leave the laptop? | When you switch, and at no other time. Anything a password manager marks as private stays put. |
| Which files can the other laptop read? | The ones you copied, for as long as Bridge remembers them (your last eight copies). It asks for them by number, never by path. File names coming in are cleaned so that they can't point outside the target folder. |
| Can others reach the file connection? | Each one has its own random key. The Mac opens a port for the moment Windows needs to connect, and accepts only the Windows laptop's address. |

The cryptography comes from the `snow` library. It's widely used but has never had a formal audit.

## Speed

Mouse movement travels as a running total. If a packet gets lost, the next one already contains the missing distance. Keys and clicks are numbered, and each packet repeats the ones that haven't been confirmed, which means that most losses are repaired by whatever is sent next.

Files would normally fill the Wi-Fi to the brim and make the mouse lag. While one laptop controls the other or sound is playing, the sender therefore watches the round-trip time and backs off as soon as packets start to queue. Nobody watching? Then it takes all the speed the network has.

Sound goes out uncompressed at 1.5 Mbit/s. Lost packets are requested again and mostly arrive in time. The buffer shrinks on a calm network and grows on a bad one. Because the two laptops' audio clocks never agree exactly, playback speed is trimmed by up to 0.5%, which you can't hear.

An idle connection costs two small packets a second. While the Mac is silent, no sound is sent and the Windows sound device is closed.

## When things go wrong

| What happens | What Bridge does |
|---|---|
| The network drops while you control the other laptop | You get your mouse and keyboard back after a second. The other laptop releases every key. |
| Bridge or the Mac crashes | Same as above, and the Mac's speakers come back on. |
| The network drops during a file copy | Copying continues from the same position. |
| A laptop sleeps or restarts | They reconnect without pairing, normally within seconds. |
| The Mac is closed, sleeps or shuts down | It says so and disconnects. The mouse comes back, the sound stops, and Windows only checks every three seconds whether the Mac is awake. |
| Windows locks | The Mac's visit ends and the edge stays shut until Windows is unlocked. Sound goes on. |
| Both laptops switch at the same moment | Windows goes first. |
| macOS doesn't allow control | The mouse comes back, and the Mac opens the settings page. |

## The code

| Path | Contents |
|---|---|
| `src/net/core.rs` | the connection as pure logic, without sockets or a clock, so tests can run it over a simulated bad network |
| `src/net/link.rs` | the same logic on a real socket |
| `src/desk.rs` | who controls whom, shared by both systems |
| `src/platform/windows/` | catching and imitating input, sound output, clipboard |
| `src/platform/windows/remote_files.rs` | the stream Explorer pastes from |
| `src/platform/macos/` | catching and imitating input, audio tap, clipboard |
| `src/files/` | listing, sending and fetching copied files |
| `src/audio/`, `src/edge.rs`, `src/keymap.rs` | sound buffer, screen edges, key table |

### Tests

Run these on Windows. The second command opens Explorer's own progress window, because it has the real Explorer paste from Bridge.

```sh
cargo test --features sim
cargo test --features sim explorer -- --ignored
```

### Working without a Mac

The `sim` feature adds `bridge sim-mac`, a stand-in for the Mac that runs on Windows. It plays a quiet tone and writes the input it receives to `input.log`. You control its mouse and keyboard by typing lines such as `enter`, `move 5 -3` and `key 8 down`. Give it a settings folder and a clipboard file of its own:

```powershell
$env:BRIDGE_HOME = "$env:TEMP\fake-mac"
$env:BRIDGE_FAKE_CLIPBOARD = "$env:TEMP\fake-mac.clip"
cargo run --features sim -- sim-mac
```

With `BRIDGE_HOME` set, a `sim` build only talks to programs on the same computer. Start the Windows side in another terminal with a different `BRIDGE_HOME`, and pair the two using the address `127.0.0.1`.

## Thanks

[audiotee](https://github.com/makeusabrew/audiotee) and [Lan Mouse](https://github.com/feschber/lan-mouse) showed how macOS audio taps and input capture behave in practice. No code was copied from either.
