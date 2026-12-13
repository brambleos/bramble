#!/bin/sh
set -eu
version=1.0
dejavu=2.37
dejavu_sha256=fa9ca4d13871dd122f61258a80d01751d603b4d3ee14095d65453b4e846e17d7
liberation=2.1.5
liberation_sha256=7191c669bf38899f73a2094ed00f7b800553364f90e2637010a69c0e268f25d0
noto=e454dbec6cefaa8ecabfbab59881a68a1af43cb9
emoji=99701e07d3d1fe1bdbcdb14964547f0fd592966f
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../browser.sh"
work=$(bramble_abs "$1")
pack=$3
out=$(bramble_abs "$4")
bramble_browser_get "dejavu-fonts-ttf-$dejavu.tar.bz2" "$dejavu_sha256" \
    "https://github.com/dejavu-fonts/dejavu-fonts/releases/download/version_$(echo "$dejavu" | tr . _)/dejavu-fonts-ttf-$dejavu.tar.bz2"
bramble_browser_get "liberation-fonts-ttf-$liberation.tar.gz" "$liberation_sha256" \
    "https://github.com/liberationfonts/liberation-fonts/files/7261482/liberation-fonts-ttf-$liberation.tar.gz"
while read -r sum path; do
    bramble_browser_get "${path##*/}" "$sum" "https://raw.githubusercontent.com/notofonts/notofonts.github.io/$noto/fonts/$path"
done <<'LIST'
478c558ea716033cd60c03438f628dfa75694dcf6b5f6d505a2f05fd2b4f3823 NotoSans/hinted/ttf/NotoSans-Regular.ttf
1df075a380fc7cb898acf64c1f7b3b4dd780de3caa860178bf929de35817a913 NotoSans/hinted/ttf/NotoSans-Bold.ttf
467e3f89eeca4108bb8710a2b9e0cf2281ac56d5b0609211a83776d0505eecb5 NotoSans/hinted/ttf/NotoSans-Italic.ttf
1b602a9d6353be42c91df097a4857b69fa2696f26703d7a33b54a15d87c2622c NotoSans/hinted/ttf/NotoSans-BoldItalic.ttf
19e72cd8d595fae5bd74a5206f5d938512e1183d4fed7abb1ec1be1d7efa5f88 NotoSerif/hinted/ttf/NotoSerif-Regular.ttf
96656aa5cec8f1d6fd0e804c1fad397e1a1cfa082e6642124e0bda68cd8363ce NotoSerif/hinted/ttf/NotoSerif-Bold.ttf
749e80e313ef711f9373c6cce17c72297ef05490b3dcda7967d1d5d90bf1183f NotoSerif/hinted/ttf/NotoSerif-Italic.ttf
c710c5b9cf354ae46e7a10472a08019b28220fafeb5887a482a76856f8f6fc0b NotoSerif/hinted/ttf/NotoSerif-BoldItalic.ttf
65b5e2b2c4a1fba9ae8be1f026cb35b03dcb8886d9b2a4147054fde12f7e767d NotoSansMono/hinted/ttf/NotoSansMono-Regular.ttf
a21ea0ba6ea49fda7b34ca39a504b487f1130885d36e1a4f9f4255b3ba6994bc NotoSansMono/hinted/ttf/NotoSansMono-Bold.ttf
LIST
bramble_browser_get OFL-noto.txt cee9892f9f0cc8fe882c9e9537ee6a89621d86ee7ceaf70b02e2b2b1c25c061a \
    "https://raw.githubusercontent.com/notofonts/latin-greek-cyrillic/NotoSans-v2.015/OFL.txt"
bramble_browser_get NotoColorEmoji.ttf 15671215ab769fdc7162a045d56fd7d7e477c51b04e6b3c761d914d8fdd6cc44 \
    "https://raw.githubusercontent.com/googlefonts/noto-emoji/$emoji/2D/fonts/NotoColorEmoji.ttf"
bramble_browser_get LICENSE-noto-emoji 6a73f9541c2de74158c0e7cf6b0a58ef774f5a780bf191f2d7ec9cc53efe2bf2 \
    "https://raw.githubusercontent.com/googlefonts/noto-emoji/$emoji/2D/fonts/LICENSE"
src() {
    for s in $browser_sources; do
        case $s in */$1) echo "$work/dist/$s"; return ;; esac
    done
    echo "!! $1 was not fetched" >&2
    exit 1
}
stage=$work/stage/web-fonts
rm -rf "$stage" "$work/web-fonts-src"
f=$stage/usr/share/fonts
l=$stage/usr/share/licenses/web-fonts
mkdir -p "$f/dejavu" "$f/liberation" "$f/noto" "$l/dejavu" "$l/liberation" "$l/noto" "$l/noto-emoji" "$work/web-fonts-src" \
    "$stage/usr/share/webkit-libs/fontconfig/conf.d"
tar xjf "$(src "dejavu-fonts-ttf-$dejavu.tar.bz2")" -C "$work/web-fonts-src"
tar xzf "$(src "liberation-fonts-ttf-$liberation.tar.gz")" -C "$work/web-fonts-src"
for n in DejaVuSans DejaVuSans-Bold DejaVuSans-Oblique DejaVuSans-BoldOblique DejaVuSerif DejaVuSerif-Bold DejaVuSerif-Italic \
    DejaVuSerif-BoldItalic DejaVuSansMono DejaVuSansMono-Bold DejaVuSansMono-Oblique DejaVuSansMono-BoldOblique; do
    cp "$work/web-fonts-src/dejavu-fonts-ttf-$dejavu/ttf/$n.ttf" "$f/dejavu/"
done
cp "$work/web-fonts-src/dejavu-fonts-ttf-$dejavu/LICENSE" "$l/dejavu/"
cp "$work/web-fonts-src/liberation-fonts-ttf-$liberation"/*.ttf "$f/liberation/"
cp "$work/web-fonts-src/liberation-fonts-ttf-$liberation/LICENSE" "$l/liberation/"
for n in NotoSans-Regular NotoSans-Bold NotoSans-Italic NotoSans-BoldItalic NotoSerif-Regular NotoSerif-Bold NotoSerif-Italic \
    NotoSerif-BoldItalic NotoSansMono-Regular NotoSansMono-Bold NotoColorEmoji; do
    cp "$(src "$n.ttf")" "$f/noto/"
done
cp "$(src OFL-noto.txt)" "$l/noto/OFL.txt"
cp "$(src LICENSE-noto-emoji)" "$l/noto-emoji/LICENSE"
cp "$dir/fonts.conf" "$stage/usr/share/webkit-libs/fontconfig/conf.d/65-web-fonts.conf"
find "$stage" -type d -exec chmod 755 {} +
find "$stage" -type f -exec chmod 644 {} +
mkdir -p "$out"
"$pack" --kind files "$stage" "$out/web-fonts.pkg" --name web-fonts --version "$version" >/dev/null
echo "$version" > "$out/web-fonts.version"
echo "built $out/web-fonts.pkg ($(( $(wc -c < "$out/web-fonts.pkg") >> 10 )) KiB)"
