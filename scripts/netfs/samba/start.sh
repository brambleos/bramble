#!/bin/sh
set -e
mkdir -p /srv/public /srv/private /srv/secure
adduser -D -H alice 2>/dev/null || true
chown alice /srv/private /srv/secure
chown nobody /srv/public
chmod 777 /srv/public
printf 'wonderland\nwonderland\n' | smbpasswd -a -s alice
exec smbd --foreground --no-process-group --debug-stdout -s /etc/samba/run.conf
