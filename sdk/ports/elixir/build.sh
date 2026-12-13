#!/bin/sh
set -eu
version=1.20.5
sha256=3d99f2e129418800817e0e5a3ce4812c34537a32d50e37578189e90c79de7062
apps="elixir eex ex_unit iex logger mix"
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"
work=$(bramble_abs "$1")
tool=$2
pack=$3
out=$(bramble_abs "$4")
otp=$(sed -n 's/^version=//p' "$dir/../erlang/build.sh")
host=$work/otp-host-$otp
lib_stamp=$(cat "$0" "$dir/elixir.c" "$dir/../lib.sh" | shasum -a 256 | cut -c1-64)
if [ -f "$work/elixir.lib-built" ] && [ "$(cat "$work/elixir.lib-built")" = "$lib_stamp" ] && [ -f "$out/elixir.pkg" ]; then
    exit 0
fi
rm -f "$work/elixir.lib-built"
[ -x "$host/bin/erl" ] || { echo "!! elixir is built with the bootstrap Erlang from the erlang port; build erlang first" >&2; exit 1; }
src=$work/elixir-$version
rm -rf "$src"
bramble_fetch "$work" "elixir-$version.tar.gz" "$sha256" \
    "https://github.com/elixir-lang/elixir/archive/refs/tags/v$version.tar.gz"
cd "$src"
pubsub=lib/mix/lib/mix/sync/pubsub.ex
sed -i.orig 's/:gen_tcp.connect(@loopback, port, @connect_opts) do/:gen_tcp.connect(@loopback, port, @connect_opts, 2000) do/' "$pubsub"
grep -q '@connect_opts, 2000)' "$pubsub" || { echo "!! could not add a connect timeout to $pubsub" >&2; exit 1; }
env -i HOME="$HOME" PATH="$host/bin:/usr/bin:/bin:/usr/sbin:/sbin" LANG=C.UTF-8 make compile >make.log 2>&1 || { tail -40 make.log; exit 1; }

stage=$work/stage/elixir
rm -rf "$stage"
mkdir -p "$stage/usr/lib/elixir/bin" "$stage/usr/lib/elixir/lib"
for a in $apps; do
    [ -f "lib/$a/ebin/$a.app" ] || { echo "!! $a was not built" >&2; exit 1; }
    mkdir -p "$stage/usr/lib/elixir/lib/$a"
    cp -R "lib/$a/ebin" "$stage/usr/lib/elixir/lib/$a/"
done
cp bin/mix "$stage/usr/lib/elixir/bin/mix"
"$host/bin/erl" -noshell -eval '
    [Lib] = init:get_plain_arguments(),
    Fs = filelib:wildcard(Lib ++ "/*/ebin/*.beam"),
    Keep = fun(F) ->
        {ok, {_, [{exports, E}]}} = beam_lib:chunks(F, [exports]),
        case lists:member({'"'"'__protocol__'"'"', 1}, E) of
            true -> ["Attr", "Dbgi", "ExCk"];
            false -> ["Attr"]
        end
    end,
    [{ok, _} = beam_lib:strip(F, Keep(F)) || F <- Fs],
    io:format("stripped ~b modules~n", [length(Fs)]),
    halt().' -extra "$stage/usr/lib/elixir/lib"

eval "$(bramble_tool)"
strip_tool=$(ls "$("$HOME/.cargo/bin/rustc" --print sysroot)"/lib/rustlib/*/bin/llvm-strip | head -1)
zig cc -target $PORT_HOST -fPIE -pie -O2 -DVERSION="\"$version\"" -o "$work/elixir-launcher" "$dir/elixir.c"
file -b "$work/elixir-launcher" | grep -q "$PORT_FILE_ARCH.*static" || { echo "!! the elixir launcher is not a static $PORT_ARCH program" >&2; exit 1; }
"$strip_tool" --strip-all "$work/elixir-launcher"
mkdir -p "$stage/usr/bin"
for p in elixir elixirc iex mix; do
    "$pack" "$work/elixir-launcher" "$stage/usr/bin/$p" --name "$p" --version "$version" --permissions home,drives,network,shell --launchpad no --stack 1M >/dev/null
    chmod 755 "$stage/usr/bin/$p"
done
rm -f "$work/elixir-launcher"
grep -rlF "$work" "$stage" >/dev/null 2>&1 && { echo "!! build paths leaked into the elixir tree: $(grep -rlF "$work" "$stage" | head -3)" >&2; exit 1; }
mkdir -p "$stage/usr/share/licenses/elixir"
cp LICENSE "$stage/usr/share/licenses/elixir/"
cp LICENSES/* "$stage/usr/share/licenses/elixir/"
"$pack" --kind files "$stage" "$out/elixir.pkg" --name elixir --version "$version" --depends erlang
echo "$version" > "$out/elixir.version"
echo "$lib_stamp" > "$work/elixir.lib-built"
