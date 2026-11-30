ziel="${2:-$1}"
[ -z "$ziel" ] && ziel="$1"
n=0
for d in $(find "$ziel" -mindepth 1 -type d -empty 2>/dev/null); do
  echo "${d#$ziel/}"
  n=$((n+1))
done
[ $n -eq 0 ] && echo "No empty folders." || { echo; echo "$n empty folder(s)"; }
