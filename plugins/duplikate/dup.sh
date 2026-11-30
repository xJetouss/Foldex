ziel="${2:-$1}"
[ -z "$ziel" ] && ziel="$1"
# ohne Zwischendatei (Android hat kein /tmp); „*“ vor dem Pfad (Binärmodus) entfernen
out=$(find "$ziel" -type f -exec sha256sum {} + 2>/dev/null | sort | awk '{h=$1; $1=""; sub(/^ +/, ""); sub(/^\*/, ""); if (h==last) { if (!shown) { print prev; shown=1 } print $0 } else { if (shown) print ""; shown=0 } last=h; prev=$0 }')
if [ -n "$out" ]; then printf "%s\n" "$out" | sed "s|^$ziel/||"; else echo "No duplicates."; fi
