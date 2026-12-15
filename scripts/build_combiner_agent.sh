#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
OUT_CLASSES="/tmp/combiner_agent_build"
OUT_JAR="$ROOT_DIR/target/combiner-agent.jar"

rm -rf "$OUT_CLASSES"
mkdir -p "$OUT_CLASSES" "$ROOT_DIR/target"

javac --release 21 -d "$OUT_CLASSES" "$ROOT_DIR"/java_agent/*.java
jar cmf "$ROOT_DIR/java_agent/MANIFEST.MF" "$OUT_JAR" -C "$OUT_CLASSES" .
echo "Built $OUT_JAR"
