#!/usr/bin/env bash
set -euo pipefail

base_sha="$1"
config="$2"
buf --version
git archive "$base_sha" proto |
  buf breaking . --config "$config" --against '-#format=tar' --against-config "$config" --error-format json
