#!/bin/bash
# What linux-pogue does with games, tried with one of our own (game.rs) on an invisible screen without a window manager.
# usage: tests/run.sh PROGRAM GAME    both built; needs Xvfb and mksquashfs
# SLOWER=5 where everything takes longer, as in an emulator.
set -u
program=$(realpath "$1") stand_in=$(realpath "$2")
work=$(mktemp -d)
own=()
over() {
    for p in "${own[@]}"; do kill "$p" 2> /dev/null; done
    wait 2> /dev/null; rm -rf "${work:?}"
}
trap over EXIT
mkdir -m 700 "$work/run"; mkdir -p "$work/home" "$work/My Game"
export HOME=$work/home XDG_RUNTIME_DIR=$work/run LINUX_POGUE_DATA=$work/data LANGUAGE=en LANG=C.UTF-8 DBUS_SESSION_BUS_ADDRESS=unix:path=/nonexistent
unset WAYLAND_DISPLAY XAUTHORITY XDG_DATA_HOME XDG_CONFIG_HOME XDG_CACHE_HOME GAMESCOPE_WAYLAND_DISPLAY
cp "$stand_in" "$work/My Game/game.x86_64"; game=$work/My\ Game/game.x86_64 log=$work/log said=$work/said
exec 5> "$work/number.pipe"
Xvfb -displayfd 5 -nolisten tcp -screen 0 1280x800x24 2> /dev/null & own+=($!)
for _ in {1..200}; do [ -s "$work/number.pipe" ] && break; sleep 0.1; done
DISPLAY=:$(head -1 "$work/number.pipe"); export DISPLAY

failed=0 count=0
is() { # WHAT EXPECTED GOT
    count=$((count + 1))
    [ "$2" = "$3" ] || { failed=$((failed + 1)); printf 'FAILED %s\n  expected: %s\n  got:      %s\n' "$1" "$2" "$3"; }
}
nap() { sleep "$(awk "BEGIN { print $1 * ${SLOWER:-1} }")"; }
until_() { # SECONDS COMMAND...
    local tries=$(($1 * 20 * ${SLOWER:-1})); shift
    while ! "$@" > /dev/null 2>&1; do tries=$((tries - 1)); [ $tries -gt 0 ] || return 1; sleep 0.05; done
}
has() { grep -qxF -- "$1" "$log"; }
start() { # OPTIONS... : the game's words follow --
    local options=() word; while [ $# -gt 0 ] && [ "$1" != -- ]; do options+=("$1"); shift; done; shift
    rm -f "$log"
    for word; do options+=(--arg "$word"); done
    "$program" launch "$game" --arg "$log" "${options[@]}" > "$said" 2>&1 & pid=$!
}
ended() { until_ 25 stopped || { echo "still running: ${FUNCNAME[1]} ${BASH_LINENO[0]}"; pkill -9 -P $pid; kill -9 $pid; }; wait $pid; status=$?; }
stopped() { ! kill -0 $pid; }
press() { "$stand_in" press "$@"; nap 0.3; }
code() { grep -oP '"code":\s*"\K[^"]+' "$said"; }
errs() { "$program" "$@" > "$said" 2> /dev/null; code; }
# the game's processes; an emulated one has its emulator's name first
playing() { pgrep -af "$work/My Game/game" | grep -v ' launch ' | cut -d' ' -f1; }
gone() { [ -z "$(playing)" ]; }
# what the program has read from files so far, and how often it has gone to sleep
read_so_far() { awk '/^rchar/ { print $2 }' "/proc/$pid/io"; }
slept() { awk '/^voluntary/ { print $2 }' "/proc/$pid/status"; }

# ---- starting
start -- quits; until_ 10 has shown; is "a game is shown" 0 $?
kill $pid; ended; is "SIGTERM ends it well" 0 $status
is "it could save" 1 "$(grep -cx saved "$log")"
is "its own folder" "start in $work/My Game" "$(grep '^start' "$log")"
mkdir "$work/else"
start --dir "$work/else" --env TEST_VALUE="a b=c" --set home=own --; until_ 10 has shown; kill $pid; ended
is "folder, variable, home" "start in $work/else|TEST_VALUE=a b=c|HOME=$LINUX_POGUE_DATA/home" "$(grep -e ^start -e ^TEST -e ^HOME "$log" | paste -sd'|')"

# ---- the menu
start --; until_ 10 has shown; nap 0.7
press 50+9 w400; echo "- open" >> "$log"; press 38 b900,500; echo "- closing" >> "$log"
press 9 w400; echo "- closed" >> "$log"; press 38
is "nothing gets through an open menu" "" "$(sed -n '/- open/,/- closing/p' "$log" | grep -E '^(key|button|motion)')"
is "after it keys come again" "key 38" "$(sed -n '/- closed/,$p' "$log" | grep '^key')"
press 50+9x1500 w400; echo "- held" >> "$log"; press 40; press 9 w400
is "Shift+Esc held opens it once" "" "$(sed -n '/- held/,$p' "$log" | grep '^key')"
press 50+9 w400 116 116 36 w600
is "a screenshot" PNG "$(head -c 4 "$HOME"/Pictures/Screenshots/*.png | tail -c 3)"
press 111 36 w600; is "standing still" T "$(ps -o stat= -p "$(playing)" | cut -c1)"
kill -STOP $pid; nap 0.3; kill -CONT $pid; sleep 0.1; kill -CONT "$(playing)"; nap 0.5 # the game a little later
is "the pause outlasts a stop of everything" T "$(ps -o stat= -p "$(playing)" | cut -c1)"
press 9 w300; is "and going on" S "$(ps -o stat= -p "$(playing)" | cut -c1)"
rm -f "$LINUX_POGUE_DATA/pause"
press 50+9 w400 111 36 w200 116 36; until_ 10 has saved; is "quitting by the menu" 0 $?
ended; is "and it ends well" 0 $status
start -- full grab; until_ 10 has shown; nap 0.7
press 50+9 w900; echo "- open" >> "$log"; press 38
is "nor with a game that holds the keyboard" "" "$(sed -n '/- open/,$p' "$log" | grep '^key')"
kill $pid; ended

icon=$(ls "$HOME"/Pictures/Screenshots/*.png | head -1)
POGUE_OVERLAY_ICON=$icon start --; until_ 10 has shown; nap 0.7; press 50+9 w500 38
is "a menu over a window" "" "$(grep 'key 38' "$log")"
before=$(read_so_far); press m300,300 m310,310 m320,320 m330,330 m340,340 m350,350 m360,360 m370,370
[ $(($(read_so_far) - before)) -lt $((4 * $(stat -c %s "$icon"))) ]; is "an open menu isn't made anew for each move of the mouse" 0 $?
kill $pid; ended
start --set window_system=any --; until_ 10 has shown; nap 0.5
before=$(slept); nap 2.5; is "without a bar it sleeps while the game runs" "$before" "$(slept)"
kill $pid; ended; is "and still ends it" 0 $status

# ---- ending
start -- starts; until_ 10 has shown; nap 0.5; kill -0 $pid; is "it stays for what a launcher started" 0 $?
kill $pid; ended; gone; is "and ends that" "0 0" "$status $?"
start -- stubborn; until_ 10 has shown; kill $pid; ended; gone; is "one that doesn't want to" "0 0" "$status $?"
start -- hangs; until_ 10 has shown; nap 0.7; press 50+9 w400 111 36 w200 116 36; ended; gone; is "one that hangs, by the menu" "0 0" "$status $?"
start -- stubborn; until_ 10 has shown; nap 0.7; press 50+9 w400 111 36 w200 116 36; until_ 10 has "asked to close"; sleep 13
kill -0 $pid; is "one that still reads may take its time" 0 $?; kill $pid; ended
start -- bad; ended; is "one that fails" "1 failed" "$status $(code)"
is "what it says is in the log" "1 1" "$(grep -c "says something" "$LINUX_POGUE_DATA/log.txt") $(grep -c "the game has ended" "$LINUX_POGUE_DATA/log.txt")"
WAYLAND_DISPLAY=/nonexistent start -- wayland; until_ 15 has shown; is "one only for Wayland starts all the same" 0 $?
kill $pid; ended

# ---- files
"$program" update now 2> /dev/null; is "update takes nothing else" 2 $?
mkdir -p "$work/pogue/a/runtime"; cp "$program" "$work/pogue/a/runtime/linux-pogue"
is "Pogue's own copy" "linux-pogue: this one belongs to Pogue, which updates it 1" "$("$work/pogue/a/runtime/linux-pogue" update 2>&1 | tr '\n' ' '; echo "${PIPESTATUS[0]}")"
is "missing" missing "$(errs launch "$work/nothing")"
head -c 300 "$game" > "$work/short"; is "not a program" not-a-program "$(errs info "$work/log")"
chmod -x "$game"; is "not without being told" not-executable "$(errs launch "$game")"
[ ! -x "$game" ]; is "and it isn't touched" 0 $?
start --allow-run --; until_ 10 has shown; is "but then" 0 $?; kill $pid; ended
is "its system" linux "$("$program" info "$work/My Game" | grep -oP '"system":\s*"\K[^"]+' | head -1)"
is "a folder without games" "[] 0" "$("$program" info "$work/else" | tr -d ' \n'; echo " $?")"
is "starting such a folder" not-a-program "$(errs launch "$work/else")"
mkfifo "$work/pipe"; is "nor a pipe" not-a-program "$(timeout 20 "$program" info "$work/pipe" 2> /dev/null | grep -oP '"code":\s*"\K[^"]+')"
is "a folder" "$game" "$("$program" info "$work/My Game" | grep -oP '"path":\s*"\K[^"]+' | head -1)"

mkdir "$work/odd" && cp "$game" "$work/odd/game" && mkfifo "$work/odd/icon.png" "$work/odd/gameinfo"
is "pipes in a folder aren't waited for" "$work/odd/game" "$(timeout 20 "$program" info "$work/odd" --icons "$work/icons" | grep -oP '"path":\s*"\K[^"]+' | head -1)"

app=$work/Some.AppImage; mkdir "$work/app"; cp "$game" "$work/app/AppRun"
printf '[Desktop Entry]\nName=Some Game\nName[de]=Ein Spiel\nExec=game\nIcon=some\nX-AppImage-Version=1.2\n' > "$work/app/some.desktop"
# a Godot game joined to its program, in the middle of which a part of the file system ends
le() { local n=$1 i; for ((i = 0; i < $2; i++)); do printf "\\x$(printf %02x $((n >> (8 * i) & 255)))"; done; }
text() { le ${#1} 4; printf %s "$1"; }
mkdir -p "$work/app/usr/bin"
{ printf ECFG; le 1 4; text application/config/name; le 13 4; le 4 4; text Boxes; } > "$work/project"
ahead=$((2 * 131072 - 50)) size=$(stat -c %s "$work/project")
{ head -c $ahead /dev/urandom; printf GDPC; le 1 4; head -c 76 /dev/zero; le 1 4; text res://project.binary; le $((ahead + 146)) 8; le "$size" 8; head -c 16 /dev/zero
    head -c 2 /dev/zero; cat "$work/project"; le $((146 + size)) 8; printf GDPC; } > "$work/app/usr/bin/game"
for how in gzip xz zstd; do
    rm -f "$app"; mksquashfs "$work/app" "$work/app.sq" -comp $how -noappend -quiet > /dev/null 2>&1 || { echo "no $how here"; continue; }
    # a program that ends where the picture begins, as the ones AppImages start with
    { head -c 8 "$game"; printf 'AI\2'; head -c 32 "$game" | tail -c 21; printf '\100\0\0\0\0\0\0\0\100\0\0\0\0\0\0\0\0\0\0\0'
        printf '\100\0\70\0\0\0\100\0\0\0\0\0'; cat "$work/app.sq"; } > "$app"
    chmod +x "$app"
    is "an AppImage ($how) is read" "Some Game|1.2" "$("$program" info "$app" | grep -oP '"(name|version)":\s*"\K[^"]+' | head -2 | paste -sd'|')"
    rm -f "$log"; "$program" launch "$app" --set appimage=unpack --arg "$log" > "$said" 2>&1 & pid=$!
    until_ 15 has shown; is "and unpacked ($how)" 0 $?; kill $pid; ended
    cmp -s "$work/app/usr/bin/game" "$(ls -d "$LINUX_POGUE_DATA"/unpacked/*/usr/bin/game | head -1)"; is "as it was ($how)" 0 $?
    is "where it saves ($how)" .local/share/godot/app_userdata/Boxes "$("$program" saves "$app" | grep -oP 'godot[^"]*' | sed 's|^|.local/share/|')"
done
head -c $(($(stat -c %s "$app") / 2)) "$app" > "$work/Half.AppImage"; chmod +x "$work/Half.AppImage"
is "half an AppImage" damaged "$(errs launch "$work/Half.AppImage" --set appimage=unpack)"
"$program" info "$work/Half.AppImage" > /dev/null 2> /dev/full; is "a full disk is no crash" 1 $?
mkdir "$work/halves"; cp "$work/Half.AppImage" "$work/halves"
is "nor for a folder" "[] 0" "$("$program" info "$work/halves" 2> /dev/full | tr -d ' \n'; echo " ${PIPESTATUS[0]}")"
is "leaves nothing behind" "" "$(find "$LINUX_POGUE_DATA/unpacked" -maxdepth 1 -name '*-new-*')"


rm -rf "${LINUX_POGUE_DATA:?}/unpacked"; mkdir "$work/app/many"; (cd "$work/app/many" && seq 4000 | split -l 1 -a 3)
rm "$app.old" 2> /dev/null; head -c 64 "$app" > "$work/head"; mksquashfs "$work/app" "$work/app.many" -noappend -quiet > /dev/null 2>&1; cat "$work/head" "$work/app.many" > "$app"
both=()
for i in 1 2; do "$program" launch "$app" --set appimage=unpack --arg "$log.$i" > "$said.$i" 2>&1 & both+=($!); done
for i in 1 2; do log=$log.$i; until_ 25 has shown; is "started twice at once ($i)" 0 $?; log=${log%.*}; done
is "all of it as it was" "" "$(diff -rq --no-dereference "$work/app" "$(ls -d "$LINUX_POGUE_DATA"/unpacked/*/ | head -1)" 2>&1 | head -3)"
rm "$app"; start -- quits; until_ 10 has shown; nap 0.5
is "one that is played stays when its AppImage goes" 1 "$(ls -d "$LINUX_POGUE_DATA"/unpacked/*/ | wc -l)"; kill $pid; ended
for pid in "${both[@]}"; do kill "$pid"; ended; done
start -- quits; until_ 10 has shown; until_ 5 eval '[ -z "$(ls "$LINUX_POGUE_DATA/unpacked")" ]'
is "and is removed later" "" "$(ls "$LINUX_POGUE_DATA/unpacked")"; kill $pid; ended

if [ -r /dev/fuse ] && [ -w /dev/fuse ]; then
    cat "$game" "$work/app.sq" > "$app"; printf 'AI\2' | dd of="$app" bs=1 seek=8 conv=notrunc status=none; chmod +x "$app"
    mkdir "$work/bin"; : > "$work/bin/fusermount"; rm -f "$log"
    PATH=$work/bin:$PATH "$program" launch "$app" --arg "$log" --arg nofuse > "$said" 2>&1 & pid=$!
    until_ 15 has shown; is "one that may not mount itself is unpacked" 0 $?; kill $pid; ended; is "and ends well" "0 1" "$status $(grep -c "once more, unpacked" "$LINUX_POGUE_DATA/log.txt")"
else
    echo "no /dev/fuse here"
fi

# ---- several copies side by side: each made-up controller (pads.c) is for one of them
if ! command -v cc > /dev/null || ! command -v python3 > /dev/null || ! unshare --map-current-user --keep-caps -m true 2> /dev/null; then
    echo "no C compiler, python3 or namespaces here: whose the controllers are isn't tested"
else
    cc -shared -fPIC -O1 -o "$work/pads.so" "$(dirname "$0")/pads.c"; mkdir "$work/players"
    unshare --map-current-user --keep-caps -m sh -c 'mount -t tmpfs none /dev/input && exec "$@"' - \
        python3 -I "$(dirname "$0")/players.py" "$program" "$game" "$work/players" "$work/pads.so" > "$said" 2>&1
    grep '^FAILED' "$said"; read -r good wrong <<< "$(grep '^[0-9]* [0-9]*$' "$said" || echo "0 1")"
    count=$((count + good + wrong)) failed=$((failed + wrong))
fi

echo "$count checks, $failed failed"
[ $failed = 0 ]
