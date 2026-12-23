#!/usr/bin/env bash
# Run docker/compose.yml as it is, with the image given, on a made-up /volume1. For CI: it
# makes /volume1 on this machine and refuses to touch one that is there.
set -euo pipefail
cd "$(dirname "$0")/.."

image=$1
name=nasdedup-hub
[ -e /volume1 ] && { echo "error: /volume1 exists; this is for a machine without one"; exit 1; }

say() { echo "--- $*"; }
for d in Media homes/dani "Time Machine" @docker/layer Media/@eaDir docker/nasdedup-hub/data; do
  sudo mkdir -p "/volume1/$d"
done
head -c 3000000 /dev/urandom | sudo tee /volume1/Media/film.mkv > /dev/null
for d in homes/dani "Time Machine" @docker/layer Media/@eaDir; do
  sudo cp /volume1/Media/film.mkv "/volume1/$d/film.mkv"
done
# One file more, or the two folders would be the copies and not the files.
echo notes | sudo tee /volume1/Media/notes.txt > /dev/null
# Only root, by its rights and not by the file's, may read this one.
sudo chown "$(id -u):100" /volume1/homes/dani/film.mkv
sudo chmod 000 /volume1/homes/dani/film.mkv
state() {
  sudo find /volume1 -path /volume1/docker/nasdedup-hub/data -prune -o -printf '%p %s %m %U %T@ %C@ %A@\n' | sort
}
# Looking at a new folder is what sets its access time, so the first look does not count.
state > /dev/null
sleep 1
before=$(state)

docker compose -f compose.test.yml config -q
docker tag "$image" "$(docker compose -f compose.yml config --images | sort -u)"
# set_up <container> <port>: the first visit, which chooses the password and then takes the folders
# as they are ticked. No scan before that.
jar=$(mktemp)
set_up() {
  for _ in $(seq 30); do
    curl -sf -o /dev/null "http://127.0.0.1:$2/setup" && break
    sleep 1
  done
  sleep 2
  if docker logs "$1" 2>&1 | grep "scanning"; then return 1; fi
  curl -sf -o /dev/null -c "$jar" --data "password=only+for+this+test&again=only+for+this+test" \
    "http://127.0.0.1:$2/setup"
  sleep 2
  if docker logs "$1" 2>&1 | grep "scanning"; then return 1; fi
  local page folders=()
  page=$(curl -sf -b "$jar" "http://127.0.0.1:$2/setup/folders")
  while read -r folder; do folders+=(--data-urlencode "folder=$folder"); done \
    < <(grep -oE 'value="[^"]*" checked' <<< "$page" | cut -d'"' -f2)
  curl -sf -o /dev/null -b "$jar" "${folders[@]}" --data "at=02:00" \
    "http://127.0.0.1:$2/setup/folders"
}
# shown <port> <page>: the page as someone who is signed in reads it, without the marks for where
# a line may end.
shown() { curl -sf -b "$jar" "http://127.0.0.1:$1$2" | sed 's/<wbr>//g'; }
docker compose -f compose.yml up -d --pull never
trap 'docker logs $name; docker compose -f compose.yml down' EXIT
set_up $name 8420
for _ in $(seq 60); do
  docker logs $name 2>&1 | grep -q "the next round starts" && break
  sleep 1
done
log=$(docker logs $name 2>&1)
grep -q "the next round starts" <<< "$log"
if grep -E "Warning|error" <<< "$log"; then exit 1; fi
[ "$(docker inspect -f '{{.RestartCount}}' $name)" = 0 ]

say "the copy in a home folder is found, and nothing from what is left out"
found=$(docker exec $name nasdedup-hub show duplicates)
echo "$found"
grep -q "2 copies of a file" <<< "$found"
grep -q "homes/dani/film.mkv" <<< "$found"
if grep -E "Time Machine|@docker|@eaDir" <<< "$found"; then exit 1; fi
sudo test -s /volume1/docker/nasdedup-hub/data/report/report.html

say "other computers can be let in"
grep -q "other computers can connect at port 8425" <<< "$log"

say "it cannot write to the shares, and changed nothing"
if docker exec $name touch /volume1/Media/x; then exit 1; fi
[ "$before" = "$(state)" ]

say "the web pages want one to sign in, and show the copy"
to=$(curl -s -o /dev/null -w '%{http_code} %{redirect_url}' http://127.0.0.1:8420/duplicates)
[[ "$to" == "303 "*/login ]]
seen=$(shown 8420 /duplicates)
grep -q "homes/dani/film.mkv" <<< "$seen"
seen=$(shown 8420 /usage)
grep -q ">$(id -un)<" <<< "$seen"
docker logs $name 2>&1 | grep "the web pages are at http://$(cat /etc/hostname).*:8420"

# shut_in <container>: what takes the web requests has no rights, no account of ours and no files.
shut_in() {
  local pid
  pid=$(docker top "$1" -eo pid,args | awk '/nasdedup-front/ {print $1}')
  sudo grep -E "^Uid:.65533.65533.65533.65533$" "/proc/$pid/status"
  sudo grep -E "^CapEff:.0+$" "/proc/$pid/status"
  [ -z "$(sudo ls -A "/proc/$pid/root/")" ]
}

say "the process that is on the network can do nothing else"
shut_in $name

say "compose.test.yml, on a kernel without seccomp as Synology's is: archives are opened"
test=nasdedup-hub-test
sudo mkdir -p /volume1/docker/$test/data /volume1/Software/NASTest/{Downloads,Excluded}
work=$(mktemp -d)
echo "something to unpack" > "$work/inside.txt"
(cd "$work" && python3 -m zipfile -c a.zip inside.txt)
sudo cp "$work/a.zip" "$work/inside.txt" /volume1/Software/NASTest/Downloads/
sudo cp "$work/a.zip" /volume1/Software/NASTest/Excluded/
cat > "$work/seccomp.json" << 'END'
{"defaultAction": "SCMP_ACT_ALLOW", "syscalls": [
  {"names": ["seccomp"], "action": "SCMP_ACT_ERRNO", "errnoRet": 22},
  {"names": ["prctl"], "action": "SCMP_ACT_ERRNO", "errnoRet": 22,
   "args": [{"index": 0, "value": 22, "op": "SCMP_CMP_EQ"}]}]}
END
cat > "$work/more.yml" << END
services: {hub-test: {security_opt: ["seccomp=$work/seccomp.json"]}}
END
compose_test() { docker compose -p test -f compose.test.yml -f "$work/more.yml" "$@"; }
compose_test up -d --pull never
trap 'docker logs $test; compose_test down; docker compose -f compose.yml down' EXIT
set_up $test 8421
for _ in $(seq 60); do
  docker logs $test 2>&1 | grep -q "the next round starts" && break
  sleep 1
done
log=$(docker logs $test 2>&1)
grep "archives were read without a seccomp filter" <<< "$log"
if grep -E "Warning|error" <<< "$log"; then exit 1; fi
found=$(docker exec $test nasdedup-hub show extracted)
grep "Downloads/a.zip" <<< "$found"
seen=$(shown 8421 /unpacked)
grep -q "a.zip" <<< "$seen"
shut_in $test
say OK
