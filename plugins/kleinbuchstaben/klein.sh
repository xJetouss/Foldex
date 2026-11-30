n=0
for f in "$@"; do
  dir=$(dirname "$f")
  name=$(basename "$f")
  neu=$(printf "%s" "$name" | tr "A-Z" "a-z")
  if [ "$neu" != "$name" ]; then
    tmp="$dir/.foldex-tmp-$$"
    mv "$f" "$tmp" && mv "$tmp" "$dir/$neu" && n=$((n+1))
  fi
done
echo "$n item(s) renamed"
