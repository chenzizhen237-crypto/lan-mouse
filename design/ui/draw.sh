#!/bin/sh
# 重画设计稿：./draw.sh tokens components screens
set -e
cd "$(dirname "$0")"
FILE="${NIB_FILE:-Code/lan-mouse/ZZ-538 新界面.nib}"
SHOTS="${SHOTS:-/tmp/lan-mouse-ui}"
run() { python3 ~/.claude/skills/nib-frontend/scripts/nib.py run "$FILE" "$@"; }
for s in "$@"; do case $s in
  tokens) run 01-tokens.js ;;
  components) run lib.js 02-components.js --shots "$SHOTS/components" ;;
  screens) run lib.js 03-screens.js --shots "$SHOTS/screens" ;;
  prototype) run 04-prototype.js --shots "$SHOTS/prototype" ;;
  *) echo "unknown step $s" >&2; exit 1 ;;
esac; done
