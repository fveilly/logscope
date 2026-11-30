#!/usr/bin/env sh
# Downloads the loghub 2k samples (https://github.com/logpai/loghub) into
# corpus/external/loghub and checks them against corpus/loghub.sha256.
#
# The data is not part of this repository: loghub is "freely available for research or
# academic work"; every copy must keep its license notice (downloaded as LICENSE) and refer
# to the loghub repository and paper (Zhu et al., "Loghub: A Large Collection of System Log
# Datasets for AI-driven Log Analytics", ISSRE 2023).
set -eu
out="${1:-corpus/external/loghub}"
base="https://raw.githubusercontent.com/logpai/loghub/master"
mkdir -p "$out"
curl -fsSL "$base/LICENSE" -o "$out/LICENSE"
for d in Android Apache BGL Hadoop HDFS HealthApp HPC Linux Mac OpenSSH OpenStack Proxifier Spark Thunderbird Windows Zookeeper; do
  mkdir -p "$out/$d"
  files="${d}_2k.log ${d}_2k.log_structured.csv ${d}_2k.log_templates.csv README.md"
  case "$d" in
    BGL) files="$files BGL_templates.csv" ;;
    HDFS) files="$files HDFS_templates.csv" ;;
  esac
  for f in $files; do
    curl -fsSL "$base/$d/$f" -o "$out/$d/$f"
  done
done
(cd "$out" && sha256sum -c --quiet "$(cd - >/dev/null && pwd)/corpus/loghub.sha256")
echo "loghub samples OK"
