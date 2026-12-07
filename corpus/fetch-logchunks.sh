#!/usr/bin/env sh
# Downloads the LogChunks data set (Zenodo record 3632351, 24 MB) into
# corpus/external/logchunks, checks it against corpus/logchunks.sha256 and writes the
# bench-mcp annotations with `logscope-corpus logchunks`.
#
# The data is not part of this repository. LogChunks is published under CC BY 4.0 by
# Brandt, Panichella and Beller ("LogChunks: A Data Set for Build Log Analysis", MSR 2020,
# https://doi.org/10.5281/zenodo.3632351); every copy must credit them. Only the logs,
# the labels, the readme and the repository list are kept.
set -eu
out="${1:-corpus/external/logchunks}"
zip="${out}-download/LogChunks.zip"
sums="$(pwd)/corpus/logchunks.sha256"
mkdir -p "${out}-download"
if [ ! -f "$zip" ]; then
  curl -fsSL "https://zenodo.org/api/records/3632351/files/LogChunks.zip/content" -o "$zip"
fi
(cd "${out}-download" && sha256sum -c --quiet "$sums")
tmp="${out}-download/unzipped"
rm -rf "$out" "$tmp"
unzip -q "$zip" -d "$tmp"
mkdir -p "$out"
for f in logs build-failure-reason readme.md repositories.txt; do
  mv "$tmp/LogChunks/$f" "$out/"
done
rm -rf "$tmp"
find "$out" -name .DS_Store -delete
cargo run -q --release -p logscope-corpus -- logchunks --dir "$out"
