#!/bin/sh
set -eu

script_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
cd "$script_dir/.."

npm ci
node scripts/bump-version.mjs
npm run build -- --bundles app,dmg "$@"
