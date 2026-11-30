ziel="${2:-$1}"
[ -z "$ziel" ] && ziel="$1"
out="$ziel/file-list.txt"
: > "$out"
n=0
for f in "$ziel"/*; do
  [ -f "$f" ] || continue
  name=$(basename "$f")
  [ "$name" = "file-list.txt" ] && continue
  size=$(wc -c < "$f")
  printf "%s\t%s bytes\n" "$name" "$size" >> "$out"
  n=$((n+1))
done
echo "$n files listed in file-list.txt"
