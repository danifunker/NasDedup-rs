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
cat > "$at/act.swift" <<'SWIFT'
import ApplicationServices
import Foundation
// act PID press NAME | act PID select TABLE ROW, where a row is its number or what it reads.
let words = CommandLine.arguments
let app = AXUIElementCreateApplication(pid_t(words[1])!)
func get(_ e: AXUIElement, _ name: String) -> AnyObject? {
    var value: AnyObject?
    return AXUIElementCopyAttributeValue(e, name as CFString, &value) == .success ? value : nil
}
func below(_ e: AXUIElement) -> [AXUIElement] { get(e, "AXChildren") as? [AXUIElement] ?? [] }
func first(_ e: AXUIElement, _ depth: Int, _ wanted: (AXUIElement) -> Bool) -> AXUIElement? {
    if wanted(e) { return e }
    if depth == 0 { return nil }
    for c in below(e) { if let found = first(c, depth - 1, wanted) { return found } }
    return nil
}
func reads(_ e: AXUIElement, _ text: String) -> Bool {
    first(e, 4) { get($0, "AXValue") as? String == text } != nil
}
guard let window = get(app, "AXFocusedWindow") ?? get(app, "AXMainWindow") else { print("no window"); exit(1) }
let top = window as! AXUIElement
if words[2] == "press" {
    let kinds = ["AXButton", "AXCheckBox", "AXRadioButton"]
    let it = first(top, 8) { get($0, "AXTitle") as? String == words[3] && kinds.contains(get($0, "AXRole") as? String ?? "") }
    guard let it else { print("not found"); exit(1) }
    // The answer comes late when a dialog opens, which is no failure.
    _ = AXUIElementPerformAction(it, "AXPress" as CFString)
} else {
    guard let table = first(top, 8, { get($0, "AXIdentifier") as? String == words[3] }) else { print("no such table"); exit(1) }
    let rows = get(table, "AXRows") as? [AXUIElement] ?? []
    let at = Int(words[4]).map { $0 - 1 } ?? rows.firstIndex { reads($0, words[4]) } ?? -1
    guard rows.indices.contains(at) else { print("no such row of \(rows.count)"); exit(1) }
    let done = AXUIElementSetAttributeValue(table, "AXSelectedRows" as CFString, [rows[at]] as CFArray)
    if done != .success { print("refused: \(done.rawValue)"); exit(1) }
}
print("done")
SWIFT
swiftc -o "$at/act" "$at/act.swift" || exit 1

try() {
  said=$("$at/act" "$pid" "$@" 2>&1)
  echo "$*: $said"
  [ "$said" = done ] || fails=$((fails + 1))
  sleep 0.7
}
press() { try press "$1"; }
row() { try select "$1" "$2"; }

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
  press Folders; row report 1; shot "$look-4-folders"
  press "File types"; row report 1; shot "$look-4-types"; press Files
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
# A Mac that keeps some folders closed: the line about it, the question before a check, and the
# page of System Settings it leads to.
mkdir -p "$at/closed"
echo "{\"done\": true, \"on_open\": false, \"folders\": [\"$HOME/Pictures\"]}" > "$at/closed/app.json"
NASDEDUP_FULL_ACCESS=no NASDEDUP_DB="$at/closed/agent.db" "$app" > "$out/app-closed.log" 2>&1 &
pid=$!
sleep 4
shot "closed-1-home"
"$at/act" "$pid" press "Check now" & asking=$!
sleep 3; shot "closed-2-question"
press "Open System Settings"; wait $asking
sleep 6; screencapture -x "$out/closed-3-settings.png"
kill $pid; killall "System Settings" 2>/dev/null
cat "$out"/app-*.log
echo "$fails steps failed"
[ "$fails" = 0 ]
