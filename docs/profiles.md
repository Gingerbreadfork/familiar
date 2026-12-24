# Profiles

A profile is a set of button bindings, scrolling and gesture timing. The
config file always has a `default` profile, even when it never mentions it,
and you can add more, for example one for an image editor and one for a
video player. The daemon applies one profile at a time, to every mouse.

```toml
[profile.default.buttons]
back = "key:alt+left"
forward = "key:alt+right"
gesture = "profile:auto"

[profile.firefox]
match = { app-id = "firefox" }
inherit = "default"

[profile.firefox.buttons]
smartshift = "key:ctrl+w"

[profile.firefox.thumb-wheel]
mode = "tabs"

[profile.slides]
inherit = "default"

[profile.slides.buttons]
back = "key:left"
forward = "key:right"
```

## What a profile holds

Each profile can have the same four tables as `default`:

| Table | |
|---|---|
| `[profile.<name>.buttons]` | Button bindings; see [buttons.md](buttons.md) |
| `[profile.<name>.scroll]` | Smooth scrolling and its speed; see [scrolling.md](scrolling.md) |
| `[profile.<name>.thumb-wheel]` | What the thumb wheel does |
| `[profile.<name>.timing]` | How long a hold and a double tap take |

Pointer speed, haptic strength, the wheel's ratchet and the other
`[device]` settings are not part of a profile and stay the same whichever
profile is active.

`inherit` names another profile to start from. Everything the profile sets
itself wins, and everything it does not set comes from the one it inherits,
which may inherit in turn. Without `inherit`, a button the profile does not
list keeps its normal behaviour, as with an empty `default`. In the example,
`firefox` keeps back and forward from `default`, closes the tab with the
button behind the wheel and switches tabs with the thumb wheel.

A profile cannot be called `auto`.

`familiar bind --profile firefox smartshift key:ctrl+w` sets a button in a
profile from the command line; see [buttons.md](buttons.md).

## Following the focused window

`match` says which window a profile is for. The daemon does not watch
windows itself: something has to tell it which window has focus, with
`familiar focus` or the `ReportFocus` D-Bus method (see [dbus.md](dbus.md)).
It keeps the last window reported and picks the profile for it:

- `app-id = "firefox"` matches a window whose app ID, or X11 class, is the
  same, ignoring case.
- `exe = "blender"` matches when the reported program's file name is exactly
  `blender`, so `/usr/bin/blender` matches. It only works with a helper that
  reports the program with `--exe`; the two scripts below do not.
- `title = "Google Meet"` matches when the window title contains it,
  ignoring case.

Every field a `match` sets must match. When several profiles match, the one
whose `match` sets more fields wins, and between those the first by name. When
none matches, or nothing has been reported yet, `default` is used. A `match`
with no fields matches nothing.

A profile without `match`, like `slides` above, is used only when you pin it.

## Pinning a profile by hand

```sh
familiar profile                # the active profile and every profile's match rule
familiar profile slides         # pin slides; focus reports no longer switch
familiar profile --auto         # follow the focused window again
```

A button can do the same with a `profile:` action: `profile:slides` pins
that profile and `profile:auto` follows the focused window again. In the
example the gesture button lets go of a pinned profile. The daemon remembers
the windows reported while a profile is pinned, so unpinning goes straight to
the profile for the window that has focus now. A pin lasts until the daemon
restarts.

`familiar status` shows the active profile whenever it is not `default`
chosen by the focused window. If the config file changes and the active or
pinned profile is gone, the daemon unpins and picks again.

The Familiar window edits the `default` profile only. While another profile
is active it says so.

## Reporting the focused window

```sh
familiar focus --app-id=firefox --title="Mozilla Firefox"
```

Every flag is optional, and `--exe` takes a path or a file name. A report
with nothing in it means no window has focus, which picks `default`.

Hyprland and Sway can tell a script about every focus change, so a short
script started with the session is enough. Start it from `exec-once` in
`hyprland.conf` or `exec` in the Sway config.

GNOME and KDE Plasma on Wayland do not tell other programs which window has
focus, so they need a small extension or KWin script that reports it. That
helper does not exist yet. Until it does, profiles there work by pinning
them, by hand or with a button.

To find a window's app ID, run `hyprctl activewindow` on Hyprland, or
`swaymsg -t get_tree` on Sway and look for `app_id`, or `class` for X11
windows.

### Hyprland

Needs `socat`. Hyprland writes `activewindow>>class,title` on its event
socket whenever focus moves. A title can contain commas, so the line is split
at the first one.

```sh
#!/bin/sh
socat -U - "UNIX-CONNECT:$XDG_RUNTIME_DIR/hypr/$HYPRLAND_INSTANCE_SIGNATURE/.socket2.sock" |
while IFS= read -r line; do
    case $line in
        'activewindow>>'*)
            window=${line#'activewindow>>'}
            familiar focus --app-id="${window%%,*}" --title="${window#*,}"
            ;;
    esac
done
```

### Sway

Needs `jq`. Wayland windows have an `app_id`, X11 windows a class instead.
A change of title in the focused window is reported too, so `title` rules
follow the tab you are on.

```sh
#!/bin/sh
swaymsg -t subscribe -m '["window"]' |
jq --unbuffered -r 'select(.change == "focus" or (.change == "title" and .container.focused)) | .container
    | (.app_id // .window_properties.class // ""), (.name // "" | gsub("\n"; " "))' |
while IFS= read -r app_id && IFS= read -r title; do
    familiar focus --app-id="$app_id" --title="$title"
done
```
