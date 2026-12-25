#!/usr/bin/env bash
# Layer rules (docs/PLAN.md, decision D1): shell -> controller -> core, down only.
#
#   1. A shell uses nasdedup-controller and nothing below it.
#   2. The controllers know no shell: no clap, no web server, no toolkit, no printing.
#   3. Only controller::job starts threads.
#   4. Core and the handlers never name the controllers.
#
# The hub is not a shell: it is a server over nasdedup-core. Its web console is one, and only
# rule 1 holds for it, since a server has threads of its own.
set -euo pipefail
cd "$(dirname "$0")/.."

SHELLS=(crates/nasdedup-agent crates/nasdedup-win32 crates/nasdedup-appkit crates/nasdedup-gtk)
CONTROLLER=crates/nasdedup-controller
BELOW='nasdedup[_-](core|handlers|imageopen)|rusqlite'
VIEWS='clap|axum|hyper|egui|eframe|ratatui|crossterm|rfd|objc2[a-z0-9_]*|gtk4?|glib|windows_sys|windows::Win32::UI'

fail=0
# rule <message> <grep output>: report hits, if any.
rule() {
  if [ -n "$2" ]; then echo "error: $1"; echo "$2"; fail=1; fi
}
# Comment lines may name anything. `|| true`: no match is the good case.
code() { grep -rnE "$1" "${@:2}" | grep -vE '^[^:]+:[0-9]+:[[:space:]]*(//|#)' || true; }

for shell in "${SHELLS[@]}"; do
  rule "$shell reaches past nasdedup-controller" \
    "$(code "$BELOW" "$shell" --include=*.rs --include=Cargo.toml)"
  rule "$shell starts threads; put slow work in a controller job" \
    "$(code 'thread::(spawn|Builder|scope)' "$shell/src")"
done
rule "the web console reaches past nasdedup-controller" \
  "$(code "$BELOW" crates/nasdedup-hub/src/web --include=*.rs)"
rule "the controllers use shell code" \
  "$(code "\b($VIEWS)(::|\.workspace| *=)" "$CONTROLLER" --include=*.rs --include=Cargo.toml)"
rule "the controllers print" "$(code '\be?print(ln)?!|\bdbg!' "$CONTROLLER/src")"
rule "a controller starts a thread; use job::Job" \
  "$(code 'thread::(spawn|Builder|scope)' "$CONTROLLER/src" --exclude=job.rs)"
rule "core or a handler names the controllers" \
  "$(code 'nasdedup[_-]controller' crates/nasdedup-core crates/nasdedup-handlers crates/nasdedup-imageopen --include=*.rs --include=Cargo.toml)"

[ "$fail" = 0 ] && echo "boundaries: OK"
exit "$fail"
