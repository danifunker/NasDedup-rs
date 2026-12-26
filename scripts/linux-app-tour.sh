#!/bin/bash
# linux-app-tour.sh APP COMMAND OUT - go through the Linux app's screens on a display of its own, light
# and dark, as a person would, and photograph each. Needs Xvfb, xdotool, xwd, xwininfo, dbus-daemon,
# at-spi2-core and python3 with gi (Atspi) and PIL. Buttons are pressed by name; GTK gives a tick box
# neither an action nor a place there, so those few are clicked where the window has them.
set -uo pipefail
app=$(realpath "$1")
command=$(realpath "$2")
mkdir -p "$3"
out=$(realpath "$3")
at=$(mktemp -d /tmp/tour.XXXX)
bash "$(dirname "$0")/app-tour-files.sh" "$command" "$at" > "$out/files.log" 2>&1 || { cat "$out/files.log"; exit 1; }
fails=0

n=90
while [ -e "/tmp/.X11-unix/X$n" ]; do n=$((n + 1)); done
Xvfb ":$n" -screen 0 1400x900x24 -nolisten tcp > "$out/xvfb.log" 2>&1 &
xvfb=$!
sleep 1
# A bus of its own, so nothing reaches the desktop the script runs on: no portal, no file manager.
mkdir -p -m 700 "$at/run" "$at/home"
bus=$(env -i HOME="$at/home" PATH=/usr/bin:/bin DISPLAY=":$n" XDG_RUNTIME_DIR="$at/run" \
  dbus-daemon --session --fork --print-address=1 --print-pid=1)
unset WAYLAND_DISPLAY
export DISPLAY=":$n" GDK_BACKEND=x11 GDK_DEBUG=no-portals GTK_A11Y=atspi HOME="$at/home" \
  XDG_RUNTIME_DIR="$at/run" DBUS_SESSION_BUS_ADDRESS=$(head -1 <<< "$bus")
trap 'kill $(tail -1 <<< "$bus") $xvfb 2>/dev/null' EXIT

cat > "$at/ax.py" <<'PY'
# ax.py NAME [N] - press the Nth shown button, tick box or menu item of that name.
import sys, warnings, gi
warnings.simplefilter("ignore")
gi.require_version("Atspi", "2.0")
from gi.repository import Atspi
desk = Atspi.get_desktop(0)
apps = [desk.get_child_at_index(i) for i in range(desk.get_child_count())]
app = next((a for a in apps if a and "nasdedup" in (a.get_name() or "").lower()), None)
if app is None: sys.exit("no app")
order = ["radio button", "check box", "toggle button", "button", "push button", "menu item"]
found = []
def walk(node):
    try:
        role, shown = node.get_role_name(), node.get_state_set().contains(Atspi.StateType.SHOWING)
        if role in order and shown and node.get_name() == sys.argv[1] and node.get_n_actions() > 0:
            found.append((order.index(role), len(found), node))
        for i in range(min(node.get_child_count(), 400)):
            child = node.get_child_at_index(i)
            if child: walk(child)
    except Exception:
        pass
walk(app)
found.sort(key=lambda f: f[:2])
nth = int(sys.argv[2]) if len(sys.argv) > 2 else 0
if len(found) <= nth: sys.exit("not found")
found[nth][2].do_action(0)
PY
cat > "$at/shot.py" <<'PY'
# shot.py OUT.png - the screen made of its windows, bottom to top: Xvfb's root misses GL windows.
import re, subprocess, sys, tempfile
from PIL import Image
def xwd(window):
    d = subprocess.run(["xwd", "-id", window, "-silent"], capture_output=True).stdout
    f = __import__("struct").unpack(">25I", d[:100])
    head, w, h, order, bpp, line, colours = f[0], f[4], f[5], f[7], f[11], f[12], f[19]
    raw = d[head + colours * 12:][: line * h]
    mode = ("RGBX", "BGRX" if order == 0 else "XRGB") if bpp == 32 else ("RGB", "BGR" if order == 0 else "RGB")
    return Image.frombuffer(mode[0], (w, h), raw, "raw", mode[1], line, 1).convert("RGB")
tree = subprocess.run(["xwininfo", "-root", "-children"], capture_output=True, text=True).stdout
screen = Image.new("RGB", (1400, 900))
for window in reversed(re.findall(r"^\s+(0x[0-9a-f]+) ", tree, re.M)):
    info = subprocess.run(["xwininfo", "-id", window], capture_output=True, text=True).stdout
    size = re.search(r"Width: (\d+)", info)
    if "IsViewable" not in info or not size or int(size.group(1)) < 20: continue
    x = int(re.search(r"Absolute upper-left X:\s+(-?\d+)", info).group(1))
    y = int(re.search(r"Absolute upper-left Y:\s+(-?\d+)", info).group(1))
    screen.paste(xwd(window), (x, y))
screen.save(sys.argv[1])
PY

shot() { sleep 1; python3 "$at/shot.py" "$out/$1.png" || { echo "no shot $1"; fails=$((fails + 1)); }; }
press() {
  said=$(python3 "$at/ax.py" "$@" 2>&1)
  echo "press $1: ${said:-pressed}"
  [ -z "$said" ] || fails=$((fails + 1))
  sleep 0.6
}
key() { for w in $(xdotool search --name '^NasDedup$'); do xdotool windowfocus "$w" 2> /dev/null; done; xdotool key "$@"; sleep 0.6; }
click() { xdotool mousemove "$1" "$2" click "${3:-1}"; sleep 0.6; }
start() {
  NASDEDUP_THEME=$2 NASDEDUP_DB=$3 "$app" > "$out/app-$1.log" 2>&1 &
  pid=$!
  # The first start takes longest on a machine that draws without a graphics card.
  for i in $(seq 40); do xdotool search --name '^NasDedup$' > /dev/null 2>&1 && break; sleep 0.5; done
  sleep 5
  kill -0 $pid || { echo "it ended"; cat "$out/app-$1.log"; exit 1; }
}
close() {
  press Close
  for i in $(seq 20); do kill -0 $pid 2> /dev/null || return; sleep 0.5; done
  echo "it did not close"; fails=$((fails + 1)); kill $pid
}

for look in light dark; do
  start "$look" "$look" "$at/data/agent.db"
  shot "$look-01-home"
  press Settings; shot "$look-02-settings"
  press Change; shot "$look-03-folders"
  press Back; press Back
  press Review; click 300 317; shot "$look-04-review"
  click 300 347 3; shot "$look-05-menu"; key Escape
  press "Which stays..."; shot "$look-06-button-menu"; key Escape
  press Folders; click 300 317; shot "$look-06-folders"
  press "File types"; click 300 317; shot "$look-06-types"; press Files
  press Back; press Search
  xdotool type --delay 50 holiday; key Return; shot "$look-07-search"
  press Back; press Look; click 300 291; shot "$look-08-advanced"
  press "Compare..."; sleep 1; shot "$look-09-beside"; key Escape
  for i in $(seq 0 15); do click 100 $((74 + i * 38)); done; shot "$look-10-last-page"
  w=$(xdotool search --name '^NasDedup$' | head -1)
  xdotool windowsize "$w" 720 480; click 100 226; shot "$look-11-small"
  close
done
# The very first start: nothing chosen yet.
mkdir -p "$at/new"
start new light "$at/new/agent.db"
shot new-1-hub
press Continue; shot new-2-no-name; key Escape
click 232 297; press Continue; shot new-3-folders
close

grep -h -e Gtk-CRITICAL -e Gtk-WARNING -e "already borrowed" -e panicked "$out"/app-*.log && fails=$((fails + 1))
echo "$fails steps failed"
[ "$fails" = 0 ]
