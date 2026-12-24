#!/bin/sh
# Runs as root after the package is installed or upgraded. Debian passes
# "configure" and the version being replaced, if any; rpm passes the number of
# copies installed, which is 1 the first time.

first=no
case "${1:-}" in
    configure) [ -n "${2:-}" ] || first=yes ;;
    # Removal was called off after the daemon had been disabled for it.
    1 | abort-remove) first=yes ;;
esac

# Applies the udev rule now, so the mouse can be reached without replugging it.
if command -v udevadm >/dev/null 2>&1; then
    udevadm control --reload || true
    udevadm trigger --subsystem-match=hidraw || true
    udevadm trigger --subsystem-match=misc --sysname-match=uinput || true
fi

if [ "$first" = no ]; then
    # Whether the daemon starts at login is left as the administrator set it.
    echo "Familiar was updated. To switch a running daemon to the new version:"
    echo "  systemctl --user daemon-reload && systemctl --user try-restart familiard"
    exit 0
fi

# Starts the daemon with each user's graphical session, from their next login.
if command -v systemctl >/dev/null 2>&1; then
    systemctl --global enable familiard.service || true
fi

echo "Familiar starts when you next log in. To start it now: systemctl --user start familiard"
exit 0
