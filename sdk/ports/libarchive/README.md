# libarchive: bsdtar, bsdcpio, bsdunzip

libarchive 3.8.11, static (`--disable-shared`, and each program asked for by name with
`--enable-bsdtar=static` and friends), linked against the libz the `zlib` port builds. bsdcat is
turned off: it duplicates `gzip -dc`.

This is the port that gives Bramble RAR. The alternative is Roshal's own `unrar`, whose licence allows
the source to be used in software that handles RAR archives but forbids placing that software in a
"freely available and distributable" program — so shipping `unrar` from Bramble's free package
repository would mean a non-free section with those terms shown next to the app. libarchive's readers
are two-clause BSD inside a two-clause BSD distribution, which is why they are here instead.

Three things to keep straight, all of them upstream's own statements rather than Bramble's:

- RAR is read-only. Upstream's README lists RAR and RAR 5 among the formats it reads; nothing in the
  tree writes it, so `bsdtar -a -c -f x.rar` fails.
- Encrypted RAR entries are unsupported and multi-volume RAR has limits. The reader's own comment for
  an encrypted entry says no data in its buffer can be trusted, and upstream's README notes "some
  limitations due to RAR's proprietary status".
- Nowhere in the distribution do the RAR readers claim to have been written from a published
  specification. `archive_read_support_format_rar5.c` decrypts a key table at run time, which is a
  reverse-engineering artefact. Anyone repeating "libarchive's RAR reader is clean-room" is repeating
  something upstream never says.

Formats, read off the object list of the `libarchive.a` these programs link against: readers for tar in
its dialects, cpio, zip, 7zip, ISO 9660, cab, lha, mtree, warc, xar and RAR 4 and 5; writers for the tar
dialects, cpio, zip, shar, ISO 9660, mtree and warc. Of the compression filters only gzip can actually
run, because the `zlib` port provides the library; bzip2, xz, zstd and lz4 are compiled and report a
missing library when used. The `--without-` flags in `build.sh` are the libraries Bramble has none of.
RAR is never written.

`bsdunzip -t` checking a ZIP that `zip.app` wrote is the useful cross-check in `make test-pkg`: two
independent implementations of the same format, neither seeing the other's source.

## Licence

`COPYING` in this directory is upstream's, copied as shipped. Every source file carries its own
two-clause notice; the two RAR readers are by Tim Kientzle and by Grzegorz Antoniak. A static binary
may be redistributed with that notice, which is what `COPYING` here and the paragraph above provide.
