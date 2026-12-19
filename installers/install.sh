#!/bin/sh
set -eu
umask 077
base=$(CDPATH='' cd -P -- "$(dirname -- "$0")" && pwd -P)
exec python3 -I -B "$base/install.py" "$@"
