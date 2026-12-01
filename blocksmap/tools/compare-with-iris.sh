#!/usr/bin/env bash
# Compares `blocksmap` with the map that the IRIS code produces (Blocks.BlocksMap.GenerateMap)
# for one database of a running container that has the Blocks classes in namespace BLOCKS.
#
#   tools/compare-with-iris.sh <container> <database directory in the container> [blocksmap binary]
#
# The database file is copied out of the container. IRIS writes changed blocks to the file lazily, so the
# database must be quiet and flushed (dismounted, or the write daemon idle for a while) or the comparison
# will report differences that are not real.
# Note that the IRIS code only reads the first block of the global catalog; databases with more than
# a few hundred globals therefore list globals that the IRIS map does not have. The script only
# compares the globals that the IRIS map knows about.
set -euo pipefail

container=${1:?container}
dir=${2:?database directory}; dir=${dir%/}/
bin=${3:-$(dirname "$0")/../target/release/blocksmap}
work=$(mktemp -d)
remote=/tmp/blocksmap-oracle-$$.txt

docker exec -i "$container" iris session IRIS -UBLOCKS >/dev/null <<EOF
set sc=##class(Blocks.BlocksMap).GenerateMap("$dir")
set g="^||BlocksMap"
set f=##class(%Stream.FileCharacter).%New()
set f.Filename="$remote"
set \$listbuild(blocks,size)=\$get(@g)
set n="" for { set n=\$order(@g@("Globals",n),1,num) quit:n=""  set names(num)=n }
set y="" for { set y=\$order(@g@("Map",y)) quit:y=""  set x="" for { set x=\$order(@g@("Map",y,x),1,v) quit:x=""  do f.WriteLine(((y-1)*size+x)_"|"_names(\$lg(v,1))_"|"_\$lg(v,2)) } }
do f.%Save()
halt
EOF
docker cp "$container:$remote" "$work/iris.txt" >/dev/null
docker exec "$container" rm -f "$remote"
docker cp "$container:${dir}IRIS.DAT" "$work/IRIS.DAT" >/dev/null

"$bin" "$work/IRIS.DAT" --dump "$work/rust.txt"

# Restrict the Rust result to the globals the IRIS map contains, then compare as sets of lines.
cut -d'|' -f2 "$work/iris.txt" | sort -u > "$work/globals.txt"
awk -F'|' 'NR==FNR { g[$0]; next } $2 in g' "$work/globals.txt" "$work/rust.txt" | sort > "$work/a.txt"
sort "$work/iris.txt" > "$work/b.txt"

if cmp -s "$work/a.txt" "$work/b.txt"; then
  echo "IDENTICAL: $(wc -l < "$work/b.txt" | tr -d ' ') blocks of $(wc -l < "$work/globals.txt" | tr -d ' ') globals"
else
  echo "DIFFERENT (kept in $work)"; diff "$work/a.txt" "$work/b.txt" | head -20; exit 1
fi
