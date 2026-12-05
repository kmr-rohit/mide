#!/bin/sh
# Record the product demo: the 1M-line Find, multi-cursor, find in files, git and the terminal.
#
#   scripts/demo.sh prepare     build the app, make the 1M-line file, print the shot list
#   scripts/demo.sh record      run the scripted demo while the screen is recorded (about 75 s)
#   scripts/demo.sh play        run the scripted demo without recording (to rehearse)
#
# Needs (System Settings, Privacy & Security), for the app you run this from (Terminal, iTerm):
#   Accessibility        so the script can press keys in mide
#   Screen Recording     for `record`
# Every keystroke is only sent while mide is the frontmost app; otherwise the script stops.
# Click away or press Ctrl-C in the terminal to abort.
#
# Output: dist/demo/mide-demo.mov, and dist/demo/demo.json with the screen size, where the
# mide window was, and when each step began. The product video in demo/ is cut from these:
#   cd demo && npm install && npm run render     (see demo/README.md)
set -e
cd "$(dirname "$0")/.."
ROOT=$(pwd)
BIN="$ROOT/target/release/mide"
BIG=$(ls "$ROOT"/target/bench-data/big-1000000.rs 2>/dev/null | head -1 || true)
OUT="$ROOT/dist/demo"
MODE="${1:-prepare}"

prepare() {
    command -v cargo >/dev/null 2>&1 || . "$HOME/.cargo/env"
    cargo build --release -p mide -p mide-bench 2>&1 | tail -1
    [ -f "$ROOT/target/bench-data/big-1000000.rs" ] || target/release/mide-bench --filter "open file" >/dev/null
    BIG="$ROOT/target/bench-data/big-1000000.rs"
    echo "Ready: $BIG ($(du -h "$BIG" | cut -f1))"
    cat <<'SHOTS'

Shot list (what `record` does, about 75 seconds):
  1.  mide opens a 1,000,000-line file (about 35 MB)                         [0:00]
  2.  Cmd-F, type "function_999992(": it jumps to the last function at once [0:08]
  3.  Esc, then Cmd-D three times on a word and type: multi-cursor edit      [0:20]
  4.  Shift-Cmd-F: find in files across the project                          [0:32]
  5.  New window on the mide repo: Ctrl-Shift-G opens the git graph          [0:44]
  6.  Ctrl-` opens a terminal session at the bottom                          [0:60]
Tip: set the display to 1440x900 or smaller, hide the Dock, turn on Do Not Disturb.
SHOTS
}

# ---- keystrokes, only while mide is in front -------------------------------------------------
front() { osascript -e 'tell application "System Events" to get name of first application process whose frontmost is true' 2>/dev/null; }
guard() { [ "$(front)" = "mide" ] || { echo "mide is not the frontmost app; stopping." >&2; stop_recording; exit 1; }; }
key()   { guard; osascript -e "tell application \"System Events\" to keystroke \"$1\" using {$2}"; }
code()  { guard; osascript -e "tell application \"System Events\" to key code $1 using {$2}"; }
type_() { guard; osascript -e "tell application \"System Events\" to keystroke \"$1\""; }
slow()  { for c in $(printf '%s' "$1" | sed 's/./& /g'); do guard; osascript -e "tell application \"System Events\" to keystroke \"$c\""; sleep 0.09; done; }
focus() { osascript -e 'tell application "mide" to activate'; sleep 1; }

# Put mide's front window at the same place every time, 16:10 and as large as the screen
# allows, so the video can frame it. Sets WIN to "x y w h" in points.
place() {
    set -- $(osascript -e 'tell application "Finder" to get bounds of window of desktop' | tr -d ',')
    SW=$3; SH=$4
    h=$((SH - 140)); w=$((h * 16 / 10)); [ $w -gt $((SW - 120)) ] && { w=$((SW - 120)); h=$((w * 10 / 16)); }
    x=$(((SW - w) / 2)); y=$((40 + (SH - 40 - h) / 2))
    guard
    osascript -e "tell application \"System Events\" to tell (first process whose frontmost is true)
        set position of window 1 to {$x, $y}
        set size of window 1 to {$w, $h}
    end tell" >/dev/null
    WIN="$x $y $w $h"; sleep .5
}

# Note when a step begins, in seconds since the recording started (only while recording).
now()  { perl -MTime::HiRes=time -e 'printf "%.2f", time'; }
mark() { [ -n "${T0:-}" ] && perl -MTime::HiRes=time -e 'printf "%s %.2f\n", $ARGV[0], time - $ARGV[1]' "$1" "$T0" >> "$OUT/marks.txt"; return 0; }

write_meta() {
    set -- $WIN
    {
        printf '{\n  "screen": {"w": %s, "h": %s},\n' "$SW" "$SH"
        printf '  "window": {"x": %s, "y": %s, "w": %s, "h": %s},\n  "marks": {' "$1" "$2" "$3" "$4"
        awk '{ printf "%s\n    \"%s\": %s", (NR > 1 ? "," : ""), $1, $2 }' "$OUT/marks.txt"
        printf '\n  }\n}\n'
    } > "$OUT/demo.json"
}

stop_recording() { [ -n "${REC_PID:-}" ] && kill -INT "$REC_PID" 2>/dev/null && wait "$REC_PID" 2>/dev/null || true; REC_PID=""; }

script() {
    BIG="$ROOT/target/bench-data/big-1000000.rs"
    "$BIN" "$BIG" & sleep 3; focus; place
    mark open; sleep 3
    # 2. Find at the end of the file
    mark find
    key f "command down"; sleep 1
    slow "function_999992("; sleep 4
    code 53 ""; sleep 1                       # Esc closes the bar
    # 3. Multi-cursor: select a word at the top, add the next three, type over them
    code 126 "command down"; sleep 1.5          # Cmd-Up: top of the file
    mark multicursor
    key d "command down"; sleep .6; key d "command down"; sleep .6; key d "command down"; sleep .6; key d "command down"; sleep 1
    slow "renamed"; sleep 3
    key z "command down"; sleep 2              # undo
    # 4. Find in files
    mark findinfiles
    key f "command down, shift down"; sleep 1
    slow "Matcher"; sleep 4
    code 53 ""; sleep 1
    # 5. Git graph in a window on the repo
    "$BIN" "$ROOT" & sleep 3; focus; place; sleep 1.5
    mark git
    key g "control down, shift down"; sleep 6
    code 53 ""; sleep 1
    # 6. Terminal
    mark terminal
    code 50 "control down"; sleep 4            # Ctrl-` (key code 50)
    slow "git log --oneline -5"; code 36 ""; sleep 4
    echo "Demo finished."
}

case "$MODE" in
    prepare) prepare ;;
    play)    prepare >/dev/null; script ;;
    record)
        prepare >/dev/null
        mkdir -p "$OUT"; rm -f "$OUT/mide-demo.mov" "$OUT/marks.txt" "$OUT/demo.json"
        echo "Recording in 5 seconds. Leave the mouse alone; Ctrl-C to abort."; sleep 5
        screencapture -v -V85 "$OUT/mide-demo.mov" & REC_PID=$!
        T0=$(now)
        trap 'stop_recording' INT TERM
        sleep 1; script
        stop_recording
        write_meta
        echo "Saved $OUT/mide-demo.mov and $OUT/demo.json. Next: cd demo && npm run render"
        ;;
    *) echo "usage: scripts/demo.sh prepare|play|record" >&2; exit 2 ;;
esac
