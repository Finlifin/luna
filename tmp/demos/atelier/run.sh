#!/bin/sh
# Copyright (c) 2026 Finlifin
# SPDX-License-Identifier: MPL-2.0
set -eu
cd "$(dirname "$0")/../../.."
for arg in "$@"; do
  if [ "$arg" = --wgpu ]; then export SILVER_WEBGPU=1; fi
done
tmp/demos/atelier/build.sh
exec "${SILVER_ATELIER_OUT:-tmp/demos/atelier/target/luna}/atelier" "$@"
