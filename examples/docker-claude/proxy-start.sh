#!/bin/sh
# Writes the host of CRYSTALLINE_HOST into the list squid.conf reads, then
# becomes Squid. Only one plain host name gets in: `.com` would open the proxy
# to every host that ends with it.
#
# Only shell builtins, because the image has little else.
set -u

case "${CRYSTALLINE_HOST:-}" in
  '')
    echo 'CRYSTALLINE_HOST is empty. Set it to the host name of your Crystalline server.' >&2
    exit 2
    ;;
  [.-]* | *[!a-zA-Z0-9.-]*)
    echo "CRYSTALLINE_HOST is '$CRYSTALLINE_HOST'. It must be one plain host name such as crystalline.example.com, without https://, port or path." >&2
    exit 2
    ;;
esac
printf '%s\n' "$CRYSTALLINE_HOST" >/tmp/crystalline-host || exit 2

exec /usr/sbin/squid-gnutls -N -f /etc/squid/squid.conf
