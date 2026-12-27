# Troubleshooting

Run `bridge doctor` on both laptops first. It catches most of what's on this page.

There's also a log at `.bridge/bridge.log` in your user folder. It never contains what you type or copy.

## The laptops can't find each other

Type the whole line the Mac shows, including the address: `bridge pair <code> <address>`. If nothing answers, Windows tells you after about six seconds what it thinks is wrong. Then go through these:

- **Local Network permission.** On the Mac, open System Settings > Privacy & Security > Local Network and switch on Bridge. If Bridge isn't listed, run `bridge pair` on the Mac again and choose Allow when macOS asks.
- **Mac firewall.** Bridge has to be allowed under System Settings > Network > Firewall > Options.
- **VPN on the Mac.** Switch it off, or allow local network access in its settings.
- **Two separate networks.** Compare the addresses under "This laptop" in `bridge status`. If the first three numbers differ, your cable and your Wi-Fi are different networks. Some routers let them talk to each other. Offices and guest networks usually don't.

Did the Mac get a new address? Paired laptops on the same network find each other again. In any other case, run `bridge pair <address>` on Windows.

You don't need a firewall rule on Windows, because it always makes the first contact.

## Let the Mac join Windows directly

When your network keeps the laptops apart, Windows can provide the Wi-Fi. This is also the quickest and most private setup, since the traffic never passes through a router or anyone else's network. It works best when the Windows laptop gets its internet from a cable.

1. On Windows, open Settings > Network & internet > **Mobile hotspot** and switch it on. Choose the 5 GHz band under Edit.
2. Join that network on the Mac. It gets its internet through Windows.
3. Run `bridge pair` on the Mac and type the line it shows on Windows.

Windows turns the hotspot off when nobody is connected. Switch off "Power saving" on the same page to stop that. On a company network, ask whether you're allowed to share the connection.

## The mouse comes straight back from the Mac

macOS hasn't given Bridge permission to use the mouse and keyboard. Bridge sends the pointer back and opens the right page on the Mac: System Settings > Privacy & Security > **Accessibility**. Switch on Bridge there and it starts working within a few seconds, in both directions.

Already switched on? Then the entry belongs to an older build. Remove it with the minus button, run `bridge stop` and `bridge`, and allow it again. If macOS asks for **Input Monitoring**, allow that too.

Password fields and the lock screen are off limits to other programs on a Mac. While a password field is active there, the Mac's keyboard can't type on Windows either.

## The pointer won't leave the screen

- Is the Mac closed or asleep, or is Windows locked? The pointer stays where you are until that changes, and `bridge status` says so. This needs version 0.4 on both laptops.
- Check `bridge status`. Is it connected, and is the side right?
- The outer 40 pixels of the edge don't switch, so that you can still hit the buttons in the corners.
- Bridge stays put while you hold a mouse button, and while a game has captured the mouse.
- Going from the Mac to Windows needs version 0.3 or later on both laptops.
- On Windows, a program running as administrator may be in front. Windows hides its input from other programs, so Bridge refuses to switch and avoids typing into it by accident. Click another window first. The Mac can't click or type in such a window either.

## The mouse is stuck on the other laptop

Press **Ctrl+Alt+B** on the Windows keyboard or **Control+Option+B** on the Mac's, whichever laptop you came from. That always works, even when the other laptop has frozen.

## Ctrl+Alt+Del and Win+L

Only the Windows keyboard can press these. When Windows locks, both laptops get their own mouse and keyboard back.

## No sound

On the Mac, open System Settings > Privacy & Security > Screen & System Audio Recording and look under **System Audio Recording Only**. Bridge has to be on. If it's off, macOS hands over silence without reporting an error.

On Windows, sound goes to the default output device. Try `bridge audio 100`.

Some protected video is silent when captured. The app or website decides that, and Bridge can't change it.

## Sound stutters or the mouse sticks for a moment

AirDrop is the usual cause. To look for nearby devices, the Mac's radio leaves your Wi-Fi channel about once a second and everything waits for it to come back. `bridge doctor` on Windows reports this as late packets.

1. On the Mac, open System Settings > General > AirDrop & Handoff. Set AirDrop to **No One** and turn off **Handoff**.
2. Plug the Windows laptop into the router with a cable. That removes half of the radio traffic.
3. Use the 5 GHz or 6 GHz network and stay close to the router.

Bridge covers for bad Wi-Fi by buffering more sound, up to `max_audio_delay_ms`. A mouse can't be buffered, so there only the steps above help.

## Scrolling does nothing in one Windows program

Some old programs only understand whole steps of a mouse wheel and ignore the finer ones a trackpad sends. Use the arrow keys or the scroll bar in those.

## Problems with copied files

**Pasting does nothing on the Mac.** Use Alt+V on a Windows keyboard, because Alt is Command there. Click into the Finder window first.

**The file landed in Downloads.** Bridge puts big files there when it isn't allowed to ask Finder which folder is open. You can allow that under System Settings > Privacy & Security > Automation > Bridge > Finder.

**"No permission to read it."** Allow Bridge under System Settings > Privacy & Security > Files and Folders.

**A big file won't paste into a browser or chat on Windows.** Most programs besides Explorer only take files that are already on the laptop. Paste into a folder first, or raise `fetch_ahead_mb`.

**Explorer left something out.** It can't take paths longer than 259 characters this way. `bridge paste` can. The log names every file that was skipped.

A few things never make the trip, or arrive changed:

- Links to other folders and the Mac's `.DS_Store` files are skipped.
- Finder tags and other Mac-only extras are lost. So are the links inside Mac apps, which means an `.app` breaks unless you zip it first.
- Characters that Windows doesn't allow in names become `_`.
- Cut (Ctrl+X) copies as well. Bridge never deletes the original.

## A screenshot doesn't paste

It has to be on the clipboard. Command+Shift+3 and Command+Shift+4 only save a file on the Mac's desktop. Add Control to copy instead, or copy that file. Both laptops need version 0.4.2.

## The Mac asks about pasting

Newer versions of macOS can ask when a program reads the clipboard. Allow Bridge under System Settings > Privacy & Security, or turn the shared clipboard off with `bridge clipboard off`.

## Something broke after an update

Check that both laptops run the same version with `bridge --version`. Then allow the permissions on the Mac again, since every new build loses them.

## Uninstall

**Windows.** Run `bridge autostart off` and `bridge stop`. Then delete the `.bridge` folder in your user folder and remove `.bridge\bin` from your PATH.

**Mac.** Run these:

```sh
bridge autostart off
bridge stop
rm -r ~/Applications/Bridge.app ~/.bridge ~/.local/bin/bridge
```
