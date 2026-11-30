d=$(date +%Y-%m-%d)
p="$1/$d"
i=2
while [ -e "$p" ]; do p="$1/$d ($i)"; i=$((i+1)); done
mkdir "$p" && echo "Folder $(basename "$p") created"
