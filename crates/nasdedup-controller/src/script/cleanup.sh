#
# To run it: bash "this file"
#   --check-only       shows what it would do and changes nothing
#   --yes              does not ask before it begins
#   --delete-for-good  also deletes where there is no recycle bin
#   --read-both        also reads copies that stay on another computer in full
#
# Works on Linux, on a Mac, on a Synology, and on Windows in Git Bash or WSL. Before each file
# goes, this checks that it is unchanged and that what stays is still there. Files go to the
# trash, and on a NAS to the recycle bin of the share. What does not pass, or fails, is left
# alone and the rest goes on. A log is written beside this script.

check_only=0 yes=0 for_good='#FORGOOD#' read_both=0
for a in "$@"; do
  case "$a" in
    --check-only) check_only=1 ;;
    --yes) yes=1 ;;
    --delete-for-good) for_good=yes ;;
    --read-both) read_both=1 ;;
    *) echo "Not known: $a. There are --check-only, --yes, --delete-for-good and --read-both."; exit 2 ;;
  esac
done

case "$(uname -s)" in
  Darwin) sys=mac ;;
  MINGW*|MSYS*|CYGWIN*) sys=gitbash ;;
  *) sys=linux; grep -qi microsoft /proc/version 2>/dev/null && sys=wsl ;;
esac

work=$(mktemp -d 2>/dev/null || mktemp -d -t nasdedup) || { echo "No temporary folder can be made."; exit 1; }
trap 'rm -rf "$work"' EXIT

here=$(cd "$(dirname "$0")" 2>/dev/null && pwd)
name="cleanup-$(date +%Y%m%d-%H%M%S).log"
log=
for folder in "$here" "$HOME" /tmp; do
  if [ -n "$folder" ] && { : >>"$folder/$name"; } 2>/dev/null; then log="$folder/$name"; break; fi
done

say() {
  printf '%s\n' "$1"
  [ -z "$log" ] || printf '%s\n' "$1" >>"$log" 2>/dev/null
}

if stat -c %s / >/dev/null 2>&1; then
  size_of() { stat -c %s "$1" 2>/dev/null; }
  time_of() { stat -c %Y "$1" 2>/dev/null; }
  device_of() { stat -c %d "$1" 2>/dev/null; }
  kind_of() { stat -f -c %T "$1" 2>/dev/null; }
else
  size_of() { stat -f %z "$1" 2>/dev/null; }
  time_of() { stat -f %m "$1" 2>/dev/null; }
  device_of() { stat -f %d "$1" 2>/dev/null; }
  kind_of() {
    local at
    at=$(df -P "$1" 2>/dev/null | awk 'NR == 2 { print $1 }')
    case "$at" in //*) echo smbfs ;; *:/*) echo nfs ;; *) echo local ;; esac
  }
fi
if command -v sha256sum >/dev/null 2>&1; then
  sum_of() { sha256sum <"$1" 2>/dev/null | cut -c1-64; }
else
  sum_of() { shasum -a 256 <"$1" 2>/dev/null | cut -c1-64; }
fi

# Two seconds, since some file systems keep no finer times. An empty time is not known.
near() {
  local d
  [ -n "$2" ] || return 0
  d=$(( $(time_of "$1" || echo 0) - $2 ))
  [ "$d" -ge -2 ] && [ "$d" -le 2 ]
}

# A name that is free in a folder.
free_name() {
  local n=2 to="$1/$2"
  while [ -e "$to" ] || [ -L "$to" ]; do to="$1/$2 $n"; n=$((n + 1)); done
  printf '%s' "$to"
}

# The recycle bin of the share something is on, and the share.
find_recycle() {
  local at
  at=$(dirname "$1")
  while [ "$at" != / ] && [ "$at" != . ]; do
    if [ -d "$at/#recycle" ]; then share=$at; return 0; fi
    [ "$at" = "$(dirname "$at")" ] && return 1
    at=$(dirname "$at")
  done
  return 1
}

delete_now() {
  if [ ! -d "$1" ] || [ -L "$1" ]; then why=$(rm -f "$1" 2>&1)
  # Never into another disk that is mounted inside.
  elif [ "$sys" = mac ]; then why=$(rm -rf -x "$1" 2>&1)
  else why=$(rm -rf --one-file-system "$1" 2>&1); fi
  if [ -e "$1" ] || [ -L "$1" ]; then why="error: ${why:-it is still there}"; else why=; fi
}

move_to() {
  why=$(mv -n "$1" "$2" 2>&1)
  if [ -e "$1" ] || [ -L "$1" ]; then why="error: ${why:-it was not moved}"; else why=; fi
}

# Take something away, to where it can be fetched back. Sets why when it could not.
take() {
  local kind to bin
  why=
  kind=$(kind_of "$1")
  if find_recycle "$1"; then
    case "$kind" in
      # Deleting over the network moves it to that bin.
      smb*|cifs*) delete_now "$1"; return ;;
    esac
    to="$share/#recycle/${1#"$share"/}"
    if mkdir -p "$(dirname "$to")" 2>/dev/null; then
      move_to "$1" "$(free_name "$(dirname "$to")" "$(basename "$to")")"
    else
      why="the recycle bin of $share cannot be written to"
    fi
    return
  fi
  case "$kind" in
    smb*|cifs*|nfs*) ;;
    *)
      if [ "$sys" = mac ]; then
        if [ -x /usr/bin/trash ] && /usr/bin/trash "$1" >/dev/null 2>&1 && [ ! -e "$1" ]; then return; fi
        bin="$HOME/.Trash"
        case "$1" in /Volumes/*) bin="/Volumes/$(printf '%s' "$1" | cut -d/ -f3)/.Trashes/$(id -u)" ;; esac
        if [ -d "$bin" ] && [ "$(device_of "$bin")" = "$(device_of "$1")" ]; then
          move_to "$1" "$(free_name "$bin" "$(basename "$1")")"
          return
        fi
      elif command -v gio >/dev/null 2>&1 && gio trash "$1" >/dev/null 2>&1 && [ ! -e "$1" ]; then
        return
      elif command -v trash-put >/dev/null 2>&1 && trash-put "$1" >/dev/null 2>&1 && [ ! -e "$1" ]; then
        return
      fi ;;
  esac
  if [ "$for_good" = yes ]; then delete_now "$1"; return; fi
  why='no recycle bin was found there; add --delete-for-good if that is what you want'
}

done_n=0 left_n=0 freed=0
ok() { done_n=$((done_n + 1)); freed=$((freed + $2)); say "OK: $1"; }
left() { left_n=$((left_n + 1)); say "Left: $1 - $2"; }

# On Windows its own bin is used, which only Windows can fill: many at a time, as it takes long to
# start.
queue=() queue_size=()
on_windows() {
  case "$sys" in
    gitbash) return 0 ;;
    wsl) case "$(kind_of "$1")" in 9p|v9fs|drvfs) return 0 ;; esac; return 1 ;;
  esac
  return 1
}
flush() {
  local i n=${#queue[@]} no at said
  [ "$n" -gt 0 ] || return
  : >"$work/list"
  for ((i = 0; i < n; i++)); do
    if [ "$sys" = wsl ]; then wslpath -w "${queue[i]}"; else cygpath -w "${queue[i]}"; fi >>"$work/list" 2>/dev/null ||
      echo >>"$work/list"
  done
  if [ "$sys" = wsl ]; then no=$(wslpath -w "$work"); else no=$(cygpath -w "$work"); fi
  MSYS_NO_PATHCONV=1 powershell.exe -NoProfile -ExecutionPolicy Bypass -File "$no\\bin.ps1" "$no\\list" "$for_good" \
    </dev/null 2>"$work/err" | tr -d '\r' >"$work/said"
  for ((i = 0; i < n; i++)); do
    said=$(sed -n "s/^$i|//p" "$work/said" | head -n 1)
    if [ "$said" = OK ]; then ok "${queue[i]}" "${queue_size[i]}"
    else left "${queue[i]}" "${said:-error: Windows did not answer: $(head -n 1 "$work/err")}"; fi
  done
  queue=() queue_size=()
}

go() {
  if [ "$check_only" = 1 ]; then ok "$1" "$2"
  elif on_windows "$1"; then
    queue+=("$1"); queue_size+=("$2")
    [ "${#queue[@]}" -lt 200 ] || flush
  else
    take "$1"
    if [ -n "$why" ]; then left "$1" "$why"; else ok "$1" "$2"; fi
  fi
}

# Whether a file is still the one that was looked at: path, size, SHA-256 or nothing, time.
unchanged() {
  if [ -L "$1" ]; then why='it is a link'; return 1; fi
  if [ ! -f "$1" ]; then why='it is not there any more'; return 1; fi
  if [ "$(size_of "$1")" != "$2" ]; then why='it has changed'; return 1; fi
  if [ -n "$3" ]; then
    if [ "$(sum_of "$1")" != "$3" ]; then why='it has changed or cannot be read'; return 1; fi
  elif ! near "$1" "$4"; then why='it has changed'; return 1; fi
}

# A file, and the identical or other version that stays: path, size, SHA-256; the same of what
# stays, its time, and whether that is on this computer.
copy() {
  if [ ! -f "$4" ]; then left "$1" "the one that stays cannot be found: $4"; return; fi
  if [ "$1" = "$4" ] || [ "$1" -ef "$4" ]; then left "$1" 'it is the one that stays'; return; fi
  if [ "$(size_of "$4")" != "$5" ]; then left "$1" "the one that stays has changed: $4"; return; fi
  if ! near "$4" "$7"; then left "$1" "the one that stays has another date: $4"; return; fi
  unchanged "$1" "$2" "$3" || { left "$1" "$why"; return; }
  if [ "$8" = here ] || [ "$read_both" = 1 ]; then
    if [ "$(sum_of "$4")" != "$6" ]; then left "$1" "the one that stays has changed: $4"; return; fi
  fi
  go "$1" "$2"
}

# A file nothing has to stay for: path, size, SHA-256 or nothing, time.
file() {
  unchanged "$1" "$2" "$3" "$4" || { left "$1" "$why"; return; }
  go "$1" "$2"
}

# A folder nothing has to stay for: path, size, and the time of the newest file in it.
folder() {
  local found
  if [ -L "$1" ]; then left "$1" 'it is a link'; return; fi
  if [ ! -d "$1" ]; then left "$1" 'it is not there any more'; return; fi
  if [ -n "$3" ]; then
    TZ=UTC0 touch -t "$3" "$work/time"
    found=$(find "$1" -type f -newer "$work/time" 2>"$work/err" | head -n 1)
    if [ -n "$found" ]; then left "$1" "something in it changed since: $found"; return; fi
    if [ -s "$work/err" ]; then left "$1" "error: $(head -n 1 "$work/err")"; return; fi
  fi
  go "$1" "$2"
}

case "$sys" in gitbash|wsl) cat >"$work/bin.ps1" <<'NASDEDUP_PS'
param($list, $forGood)
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = New-Object Text.UTF8Encoding $false
#BIN#
$n = 0
foreach ($path in [IO.File]::ReadAllLines($list)) {
  try { $why = if ($path) { Remove-It $path ($forGood -eq 'yes') } else { 'it has no name on Windows' } }
  catch { $why = "error: $($_.Exception.Message)" }
  if (-not $why) { $why = 'OK' }
  [Console]::WriteLine("$n|" + ($why -replace '[\r\n]+', ' '))
  $n++
}
NASDEDUP_PS
esac

say "#COUNT# to be removed, $((#BYTES# / 1048576)) MB. $(date '+%Y-%m-%d %H:%M:%S')"
[ -z "$log" ] || echo "Log: $log"
if [ "$check_only" = 0 ] && [ "$yes" = 0 ]; then
  printf 'Type YES to go on: '
  read -r answer
  if [ "$answer" != YES ]; then say 'Nothing was changed.'; exit 0; fi
fi

#FILES#
flush
if [ "$check_only" = 1 ]; then say "$done_n can go, $left_n would be left. Nothing was changed."
else say "$done_n removed, $left_n left. $((freed / 1048576)) MB. $(date '+%Y-%m-%d %H:%M:%S')"; fi
