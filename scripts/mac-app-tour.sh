#!/bin/bash
# mac-app-tour.sh APP COMMAND OUT - go through the Mac app's windows by accessibility, as a person would,
# and photograph each. Needs the rights to do both, which GitHub's machines have.
set -uo pipefail
app=$1
command=$(cd "$(dirname "$2")" && pwd)/$(basename "$2")
out=$3
mkdir -p "$out"
at=$(mktemp -d /tmp/tour.XXXX)
bash "$(dirname "$0")/app-tour-files.sh" "$command" "$at" > "$out/files.log" 2>&1 || { cat "$out/files.log"; exit 1; }
name=$(basename "$app")
fails=0

cat > "$at/window.swift" <<'SWIFT'
import CoreGraphics
import Foundation
let pid = Int(CommandLine.arguments[1])!
let all = CGWindowListCopyWindowInfo([.optionOnScreenOnly], kCGNullWindowID) as! [[String: Any]]
for w in all where w["kCGWindowOwnerPID"] as? Int == pid && (w["kCGWindowLayer"] as? Int ?? 0) < 200 {
    print(w["kCGWindowNumber"] as! Int); break
}
SWIFT
swiftc -o "$at/window" "$at/window.swift"

shot() { sleep 1; screencapture -x -o -l"$("$at/window" "$pid")" "$out/$1.png" || { echo "no shot $1"; fails=$((fails + 1)); }; }
ax() { osascript -e "tell application \"System Events\" to tell (first process whose unix id is $pid)" -e "$1" -e 'end tell' 2>&1; }
# Every button is somewhere below the window; the first of that name is pressed.
press() {
  said=$(ax "set all to entire contents of window 1
    repeat with e in all
      try
        if (name of e is \"$1\" or title of e is \"$1\") and (role of e is in {\"AXButton\", \"AXCheckBox\", \"AXRadioButton\"}) then
          perform action \"AXPress\" of e
          return \"pressed\"
        end if
      end try
    end repeat
    return \"not found\"")
  echo "press $1: $said"
  [ "$said" = pressed ] || fails=$((fails + 1))
}
# Row $2 of the table with that name, or in the sidebar the one that reads so.
row() {
  said=$(ax "repeat with e in (entire contents of window 1)
      try
        if value of attribute \"AXIdentifier\" of e is \"$1\" then
          set n to 0
          repeat with r in rows of e
            set n to n + 1
            set reads to \"\"
            try
              set reads to value of static text 1 of UI element 1 of r
            end try
            if \"$2\" is (n as text) or \"$2\" is reads then
              set value of attribute \"AXSelected\" of r to true
              return \"selected\"
            end if
          end repeat
        end if
      on error what
        if what does not contain \"AXIdentifier\" then log what
      end try
    end repeat
    return \"not found\"")
  said=$(tail -n 1 <<< "$said")
  echo "row $1 $2: $said"
  [ "$said" = selected ] || fails=$((fails + 1))
}

for look in light dark; do
  NASDEDUP_THEME=$look NASDEDUP_DB="$at/data/agent.db" "$app" > "$out/app-$look.log" 2>&1 &
  pid=$!
  sleep 5
  kill -0 $pid || { echo "it ended"; cat "$out/app-$look.log"; exit 1; }
  shot "$look-1-home"
  ax 'return entire contents of window 1' > "$out/$look-tree.txt"
  press Settings; shot "$look-2-settings"
  press Change; shot "$look-3-folders"
  press Back; press Back
  press Review; row report 2; shot "$look-4-review"
  press Back; press Search; shot "$look-5-search"
  press Back; press Advanced; shot "$look-6-advanced"
  row pages Duplicates; row report 1; shot "$look-7-duplicates"
  row pages "Same pictures"; row report 1; shot "$look-8-pictures"
  press "Compare..."; sleep 3; shot "$look-9-beside"
  ax 'keystroke "w" using command down'
  ax 'keystroke "q" using command down'
  for i in $(seq 20); do kill -0 $pid 2>/dev/null || break; sleep 0.5; done
  if kill -0 $pid 2>/dev/null; then echo "it did not quit"; fails=$((fails + 1)); kill $pid; fi
done
# A check from the app itself, which has to open a new archive through the confined helper.
(cd "$at/files/Documents" && python3 -m zipfile -c ../Downloads/new.zip "Letter 3.txt")
export NASDEDUP_DB="$at/data/agent.db"
"$app" > "$out/app-check.log" 2>&1 &
pid=$!
sleep 4
press "Check now"
found=no
for i in $(seq 60); do
  if "$command" show contents "$at/files/Downloads/new.zip" 2>/dev/null | grep -q "Letter 3.txt"; then found=yes; break; fi
  sleep 1
done
sleep 3
shot "check-1-done"
[ $found = yes ] || { echo "the app opened no archive"; "$command" show errors; fails=$((fails + 1)); }
kill $pid
# The very first start: nothing chosen yet.
NASDEDUP_DB="$at/new/agent.db" "$app" > "$out/app-new.log" 2>&1 &
pid=$!
sleep 4
shot "new-1-hub"
press "No, only check this computer"; press Continue; shot "new-2-folders"
kill $pid
# Many folders in a small window: the lines scroll, the title and the buttons stay.
mkdir -p "$at/many"
python3 - "$at" <<'PY'
import json, os, sys
at = sys.argv[1]
folders = [f"{at}/files/Folder {i}" for i in range(1, 41)]
for f in folders: os.makedirs(f)
json.dump({"done": True, "on_open": False, "folders": folders}, open(f"{at}/many/app.json", "w"))
PY
NASDEDUP_DB="$at/many/agent.db" "$app" > "$out/app-many.log" 2>&1 &
pid=$!
sleep 4
ax 'set size of window 1 to {860, 570}'
press Settings; press Change; shot "many-1-top"
ax 'set value of scroll bar 1 of scroll area 1 of window 1 to 1'
shot "many-2-end"
press Back; press Advanced; shot "many-3-advanced"
kill $pid
cat "$out"/app-*.log
echo "$fails steps failed"
[ "$fails" = 0 ]
