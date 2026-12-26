#!/bin/sh
# Rebuilds the browser interface's stylesheet into src/web_ui/.
# Run it after changing web/input.css, or the classes in src/web_ui/index.html or app.js.
set -eu
cd "$(dirname "$0")"
[ -d node_modules ] || npm ci --no-fund --no-audit
npx @tailwindcss/cli -i input.css -o ../src/web_ui/style.css --minify
