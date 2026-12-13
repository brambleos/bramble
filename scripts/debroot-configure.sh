set -e
T=/t
run() { chroot "$T" "$@"; }
has() { [ -x "$T$1" ]; }
has /usr/sbin/iconvconfig && run /usr/sbin/iconvconfig && echo "configure: iconvconfig"
for l in "$@"; do
    name=${l%%.*}
    if [ -f "$T/usr/share/i18n/locales/$name" ]; then
        run /usr/bin/localedef --no-archive -i "$name" -f UTF-8 "$l" && echo "configure: locale $l"
    else
        echo "configure: no locale source for $name"
    fi
done
for c in /usr/bin/glib-compile-schemas /usr/lib/aarch64-linux-gnu/glib-2.0/glib-compile-schemas; do
    if has $c && [ -d "$T/usr/share/glib-2.0/schemas" ]; then
        run $c /usr/share/glib-2.0/schemas && echo "configure: glib schemas"
        break
    fi
done
for q in "$T"/usr/lib/aarch64-linux-gnu/gdk-pixbuf-2.0/gdk-pixbuf-query-loaders; do
    [ -x "$q" ] || continue
    run /usr/lib/aarch64-linux-gnu/gdk-pixbuf-2.0/gdk-pixbuf-query-loaders --update-cache && echo "configure: pixbuf loaders"
done
if has /usr/lib/aarch64-linux-gnu/libgtk-3-0t64/gtk-query-immodules-3.0; then
    run /usr/lib/aarch64-linux-gnu/libgtk-3-0t64/gtk-query-immodules-3.0 --update-cache && echo "configure: gtk input modules"
fi
if has /usr/lib/aarch64-linux-gnu/glib-2.0/gio-querymodules && [ -d "$T/usr/lib/aarch64-linux-gnu/gio/modules" ]; then
    run /usr/lib/aarch64-linux-gnu/glib-2.0/gio-querymodules /usr/lib/aarch64-linux-gnu/gio/modules && echo "configure: gio modules"
fi
if has /usr/bin/update-mime-database && [ -d "$T/usr/share/mime/packages" ]; then
    PKGSYSTEM_ENABLE_FSYNC=0 run /usr/bin/update-mime-database /usr/share/mime && echo "configure: mime database"
fi
if has /usr/bin/gtk-update-icon-cache; then
    for d in "$T"/usr/share/icons/*/; do
        [ -f "$d/index.theme" ] && run /usr/bin/gtk-update-icon-cache -q -f -t "/usr/share/icons/$(basename "$d")" && echo "configure: icon cache $(basename "$d")"
    done
fi
if has /usr/bin/fc-cache; then
    run /usr/bin/fc-cache -s -f >/dev/null 2>&1 && echo "configure: font cache"
fi
has /usr/sbin/ldconfig && run /usr/sbin/ldconfig && echo "configure: ld.so.cache"
rm -rf "$T/work" "$T/var/cache/ldconfig/aux-cache"
exit 0
