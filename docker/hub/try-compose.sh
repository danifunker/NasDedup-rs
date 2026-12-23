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
sudo chown 1026:100 /volume1/homes/dani/film.mkv
sudo chmod 000 /volume1/homes/dani/film.mkv
state() {
  sudo find /volume1 -path /volume1/docker/nasdedup-hub/data -prune -o -printf '%p %s %m %U %T@ %C@ %A@\n' | sort
}
# Looking at a new folder is what sets its access time, so the first look does not count.
state > /dev/null
sleep 1
before=$(state)

docker compose -f compose.test.yml config -q
docker tag "$image" "$(docker compose -f compose.yml config --images)"
docker compose -f compose.yml up -d --pull never
trap 'docker logs $name; docker compose -f compose.yml down' EXIT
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

say "it cannot write to the shares, and changed nothing"
if docker exec $name touch /volume1/Media/x; then exit 1; fi
[ "$before" = "$(state)" ]
say OK
