#!/bin/sh
mkdir -p /srv/nfs/pub /srv/nfs/home/bob
adduser -D -H -u 1000 bob 2>/dev/null || true
chmod 777 /srv/nfs/pub
chown 1000:1000 /srv/nfs/home/bob
chmod 755 /srv/nfs /srv/nfs/home
echo hello > /srv/nfs/readme.txt
cat > /etc/exports <<X
/srv/nfs (rw,root_squash,insecure)
X
rpcbind -w
exec unfsd -d -e /etc/exports -n 2049 -m 20048
