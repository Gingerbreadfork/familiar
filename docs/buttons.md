# Buttons and gestures

Buttons are set in `[profile.default.buttons]` in the config file. The daemon
applies changes as soon as the file is saved. Other profiles, for one program
or picked by hand, are described in [profiles.md](profiles.md).

```toml
[profile.default.buttons]
back = "key:alt+left"
forward = "key:alt+right"
middle = "mouse:middle"
smartshift = "smartshift:toggle"
haptic = { tap = "key:super", hold = "haptic:completed", up = "key:volumeup", down = "key:volumedown" }
```

## Buttons

| Name | Button |
|---|---|
| `middle` | Pressing the wheel |
| `back` | Lower of the two side buttons |
| `forward` | Upper of the two side buttons |
| `smartshift` | The button behind the wheel |
| `haptic` | The thumb panel |
| `gesture` | The side button nearest the front, ahead of forward and back |

Left and right click cannot be changed. A button you do not list keeps its
normal behaviour.

## Actions

| Action | Does |
|---|---|
| `key:ctrl+shift+t` | A keyboard shortcut that follows the button: Ctrl, Shift, Alt and Super stay down while you hold it and the other keys are pressed once, so `key:alt+tab` keeps the window switcher open until you let go. A key on its own is held. Names: letters and digits, `f1` to `f24`, `ctrl`, `shift`, `alt`, `super`, `enter`, `esc`, `tab`, `space`, `up`, `pageup`, `home`, `volumeup`, `mute`, `playpause`, `next`, `brightnessup`, `print` and more, or any evdev name such as `KEY_ZOOM` |
| `press:alt+tab` | The same shortcut pressed and let go at once, however long you hold the button |
| `mouse:left` | A mouse button: `left`, `right`, `middle`, `back`, `forward` |
| `shell:command` | Runs the command with `sh -c`; `FAMILIAR_CONTROL` and `FAMILIAR_GESTURE` say what triggered it. Under the systemd service it is started with `systemd-run` as a unit of its own, so it can use the network, which the daemon cannot, and it keeps running when the daemon restarts |
| `haptic:completed` | Plays a waveform; `familiar haptic` lists them |
| `dpi:1600` | Sets the DPI |
| `dpi-cycle:800,1600,3200` | Steps to the next DPI in the list after the current one, or to the first when the current DPI is not in it |
| `dpi-shift:400` | Uses this DPI while the button is held, for precise work. It fits a button bound straight to it, `hold` and `toggle`; in the other gestures it does nothing |
| `smartshift:toggle` | Switches the wheel between ratchet and free spin |
| `host:2` | Easy-Switch to channel 2 |
| `profile:gimp` | Pins the `gimp` profile; `profile:auto` follows the focused window again. See [profiles.md](profiles.md) |
| `none` | Does nothing |

A button bound straight to an action follows the button: `key:` shortcuts and
mouse buttons stay pressed while you hold it. A button bound to another mouse
button, such as `back = "mouse:middle"`, is remapped inside the mouse, so the
mouse sends that button itself and nothing is injected. Like every binding it
lasts while the daemon runs; stopping the daemon puts the button back.

## Gestures

Give a table instead of a single action:

| Key | When |
|---|---|
| `tap` | Pressed and released |
| `double` | Tapped twice quickly. Only when this is set does a single tap wait a moment to see whether a second follows |
| `hold` | Held for half a second without moving; the action lasts until release. See [Timing](#timing) to change how long |
| `up`, `down`, `left`, `right` | Held while moving the mouse that way, then released |
| `up-left`, `up-right`, `down-left`, `down-right` | Setting any of these switches to eight directions |
| `toggle` | Press once to hold the action down, press again to let go; for anyone who finds holding a button hard. Cannot be combined with the others |

The pointer keeps moving while you swipe; only the direction is used.

## Several actions at once

Anywhere an action goes, a list of actions in square brackets can go instead.
Here a hold on the thumb panel opens the window switcher and taps back so you
feel that it registered:

```toml
[profile.default.buttons]
haptic = { tap = "key:super", hold = ["key:super+tab", "haptic:knock"] }
back = ["key:alt+left", "haptic:sharp-collision"]

[profile.default.thumb-wheel]
tap = ["key:playpause", "haptic:damp-collision"]
```

The actions start in the order written. A list bound straight to a button, or
set for `hold` or `toggle`, follows the button: each action that can be held,
such as a `key:` shortcut, a mouse button or `dpi-shift`, stays held as it
would on its own, and they are all let go in reverse order when you release
the button. The other actions run once. For `tap`, `double`, a swipe and a
thumb wheel tap, each action is pressed and let go before the next one starts.

A list needs at least two actions and cannot contain `none` or another list.
A button bound to a list that includes a mouse button is not remapped inside
the mouse; the daemon sends the click itself. The window shows a list in words
but cannot edit it; change it here, or replace it with a single action in the
window.

## From the command line

`familiar bind` changes the config file for you and has the daemon apply it
straight away, keeping comments and the previous version as `.bak`:

```sh
familiar bind                     # what each button does
familiar bind back key:alt+left
familiar bind haptic tap=key:super up=key:volumeup down=key:volumedown
familiar bind gesture 'shell:notify-send hello'
familiar unbind back              # make it normal again
```

Gestures replace the button's whole binding, so name every gesture it should
have. Quote an action that contains spaces. Several actions, or a gesture
given more than once, make a list: `familiar bind haptic hold=key:super+tab
hold=haptic:knock`. `--profile work` changes another profile instead of
`default`.

## Timing

How long a press takes to become a hold, and how quickly a second tap must
follow to make a double tap, can be changed for each profile. Both are in
milliseconds:

```toml
[profile.default.timing]
hold-ms = 800
double-ms = 400
```

`hold-ms` is normally 500 and can be from 150 to 2000. `double-ms` is normally
300 and can be from 100 to 1000. A value outside that range is treated as the
nearest end of it.

## While the screen is locked

Nothing is sent while the session is locked, and anything held is let go.
That includes smooth scrolling and a thumb wheel mode, so the wheels rest too.

The daemon learns that the session is locked from the login service, which
GNOME and KDE Plasma tell when they lock. A screen locker that does not tell
it is not noticed, and bindings keep working behind it.
`loginctl show-session auto -p LockedHint` shows what the daemon sees.

## When something does not work

`familiar status` lists bindings the mouse could not take under
"not applied", for example a button the mouse does not have or a key name
that is not known. `familiar check` finds the second kind without the mouse.
`familiar undivert` puts every button back to normal at any time.
