#!/bin/sh
set -eu

cd /app/server

case "${1:-start}" in
    start)
        if [ "${DB_MIGRATE:-true}" = "true" ]; then
            paledove-server migrate
        fi
        paledove-server init-admin
        exec paledove-server start
        ;;
    migrate)
        exec paledove-server migrate
        ;;
    seed)
        exec paledove-server seed
        ;;
    init-admin)
        exec paledove-server init-admin
        ;;
    init)
        paledove-server migrate
        exec paledove-server seed
        ;;
    *)
        exec "$@"
        ;;
esac
