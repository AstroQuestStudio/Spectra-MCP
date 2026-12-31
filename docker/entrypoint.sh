#!/bin/sh
# SPECTRA_HEADED=1 : Chrome avec une vraie fenêtre, sur un écran virtuel. Sinon : sans fenêtre.
# stdout est réservé au protocole MCP : rien d'autre ne doit y écrire.
set -eu
if [ "${SPECTRA_HEADED:-0}" = 1 ]; then
    mkdir -p -m 1777 /tmp/.X11-unix
    Xvfb :99 -screen 0 "${SPECTRA_WINDOW_SIZE:-1920x1080}x24" -nolisten tcp >/dev/null 2>&1 &
    i=0
    while [ ! -S /tmp/.X11-unix/X99 ]; do
        i=$((i + 1))
        [ "$i" -le 50 ] || { echo "écran virtuel (Xvfb) indisponible" >&2; exit 1; }
        sleep 0.1
    done
    export DISPLAY=:99
fi
exec spectra-server "$@"
