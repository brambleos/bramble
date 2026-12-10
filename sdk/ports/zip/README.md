# zip and unzip

Info-ZIP's `zip 3.0` (2008-07-07) and `unzip 6.0` (2009-04-29), which are still the newest releases of
either project: Void, Gentoo and MacPorts all package exactly these two tarballs. The port builds both
and packs `zip.app` and `unzip.app`. `zipcloak`, `zipnote` and `zipsplit` also build and are not
packed - they have no business in a desktop archive toolkit - and `unzip -p` covers what `funzip` was
for.

## Where the sources come from, and why that is awkward

Info-ZIP currently has no script-fetchable download endpoint, all three checked from this machine on
2026-12-09:

- `https://info-zip.org` resolves but presents a certificate for `www.goatley.com`, so no TLS client
  completes the handshake. `https://www.info-zip.org/` redirects to SourceForge.
- `ftp.info-zip.org` does not resolve, and the mirrors named on the home page (mirrorservice.org,
  switch.ch, CTAN) return 404 for the source directory.
- `https://downloads.sourceforge.net/infozip/...` answers `403`.

So the port pins the digest of the release and lists mirrors: MacPorts' distfiles first, SourceForge
second. `bramble_fetch` (`sdk/ports/fetch.sh`) computes the digest of whatever it downloads and
refuses anything that does not match, so the mirror cannot change what is built:

| file | bytes | SHA-256 | fetched from |
|---|---|---|---|
| `zip30.tar.gz` | 1118845 | `f0e8bb1f9b7eb0b01285495a2699df3a4b766784c1765a8f1aeedf63c0806369` | `distfiles.macports.org/zip/zip30.tgz` |
| `unzip60.tar.gz` | 1376845 | `036d96991646d0449ed0aa952e4fbe21b476ce994abc276e49d30e686708bd37` | `distfiles.macports.org/unzip/unzip60.tar.gz` |

Both digests are the ones Void pins for the SourceForge files, and both files were fetched here from
MacPorts and matched, which is as close to a verified release as Info-ZIP makes it: upstream publishes
MD5 sums only, so there is no upstream SHA-256 to check against. If you re-check them, expect the
digest to be identical and the URL to be a mirror.

## Licence

`LICENSE` here is the licence zip 3.0 ships (2007-Mar-4); `LICENSE.unzip` is the one unzip 6.0 ships
(2009-Jan-02). Both are BSD-like and allow commercial use and redistribution of the compiled
binaries, with one condition that matters for Bramble: a binary redistribution has to reproduce the
copyright notice, the definition list and the conditions, which is why the two files sit in this
directory next to `build.sh` and travel with the apps published from it.

The licence also asks that altered versions be "plainly marked as such". The flag set in `build.sh`
does differ from what the upstream probe would have chosen - no bzip2 members, `-DDATE_FORMAT=DF_YMD`,
`-DNO_LCHMOD`, `-std=gnu89` forced (a modern compiler otherwise mis-detects `memset` and zip ends up
declaring its own) - and this file is where that is recorded.

## Age, said plainly

UnZip 6.0 is a 2009 codebase, and the fixes distributions carry for it (the two 2005 oversized-entry
overflows CAN-2005-4667 and CAN-2005-4668, and the 2008 symlink path issue) live in those
distributions' patch sets, not upstream, so **this port applies none of them**. Use `bsdunzip`, from
the libarchive port, on a ZIP archive you did not make: it is a maintained codebase doing the same
job. Writing archives with `zip` is the less exposed direction.
