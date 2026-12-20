# Source license and redistribution

## Frostlight source notice

The following notice applies to Frostlight's original source throughout
this alpha, including its original native code, Rust packages, scripts,
tests and documentation. The [LICENSE](../LICENSE) file contains Mozilla's
[unmodified MPL 2.0](https://www.mozilla.org/en-US/MPL/). Third-party works
retain their own terms and notices. This notice makes no ownership claim
over dependencies, upstream patches or third-party compatibility code.

> This Source Code Form is subject to the terms of the Mozilla Public
> License, v. 2.0. If a copy of the MPL was not distributed with this
> file, You can obtain one at https://mozilla.org/MPL/2.0/.

Keep this notice with the source. Include it with individual files if
separated from the tree. For new source files, a comment with
`SPDX-License-Identifier: MPL-2.0` also identifies the license. See
[Mozilla's guidance](https://www.mozilla.org/en-US/MPL/2.0/FAQ/).
The optional Exhibit B restriction has not been applied.

## Source alpha

Distribute only a [reviewed export](source.md). It contains build recipes
and dependency references. It excludes the Cargo registry, native library
archives, compiled apps, experimental sign-in client and local research
patches. Vendoring dependencies or distributing packages adds obligations.

- Run `python3 scripts/release-preflight --release` from a trusted checkout.
  Add `--tree PATH` to compare a fresh export against that checkout. This
  offline check verifies the MPL text, package license fields, Opus notice,
  selected regression files and lockfile origins. It looks for excluded
  paths, embedded credentials and workstation identifiers. Inspect findings
  locally. A clean result cannot prove authorship, detect every secret,
  check dependency advisories or clear binaries for release.
- Confirm rights for contributed code, inline graphics and fixtures. Keep
  third-party notices intact. The launcher draws inline paths and obtains
  app icons from the connected Mac. Do not bundle users' icons, previews
  or captures with a release.
- Review the two lockfiles on every dependency update. At this review they
  covered 691 distinct registry package/version pairs, including optional,
  build-only and other-platform dependencies. All had registry checksums
  and declared license metadata. This count is not a binary inventory.

### Local patch and Rust dependencies

`launcher/Cargo.toml` patches the old `xattr` dependency of
[zed-async-tar](https://docs.rs/crate/zed-async-tar/0.5.0-zed).
The [local package](../launcher/xattr-compat/Cargo.toml) occupies version
0.2.3 and [re-exports](../launcher/xattr-compat/src/lib.rs) the registry
[xattr 1.7.0](https://docs.rs/crate/xattr/1.7.0/source/Cargo.toml).
Its one-line adapter contains no upstream implementation. The local version
number alone does not establish provenance or license. Both upstream xattr
versions declare MIT or Apache-2.0. Preserve applicable notices for the
actual linked code. Recheck any change to the adapter separately.

The pinned [GPUI crate](https://docs.rs/crate/gpui/0.2.2/source/Cargo.toml)
declares Apache-2.0. Check the exact published crates, including bundled C,
assembly, fonts and data. Preserve [Apache licenses and applicable NOTICE
material](https://www.apache.org/licenses/LICENSE-2.0), MIT, BSD, ISC and
[Unicode](https://www.unicode.org/license.txt) notices as applicable.
Resolve alternative licenses explicitly and honor both sides of combined
licenses, including [ring](https://docs.rs/crate/ring/0.17.14) and
`unicode-ident`. The lockfiles include MPL-2.0 packages `option-ext`,
`cbindgen` and `dwrote`. Determine which actually ship for each target.

### Apple sign-in and Pippin

The excluded development client used
[Pippin's protocol implementation at 9c463a4](https://github.com/jonesy827/pippin/tree/9c463a4e552c25d791b82309dc849d7d7c675acd/src/proto)
as an interoperability reference. Its [manifest](https://github.com/jonesy827/pippin/blob/9c463a4e552c25d791b82309dc849d7d7c675acd/Cargo.toml)
declares AGPL-3.0-or-later. Its [credits](https://github.com/jonesy827/pippin/blob/9c463a4e552c25d791b82309dc849d7d7c675acd/README.md)
also identify iShareScreen research. Local experimental patches include
upstream context. Keep the patches and modified builds out of the alpha.

The public tree contains no Apple sign-in helper, console-state header,
password prompt, or Pippin code. No Pippin library is linked. Before including
any of the omitted material,
establish the origin of the authentication, handshake, display messages,
record handling and fixtures. Shared wire constants alone cannot resolve
whether expressive code was adapted. Document independent implementation
or obtain suitable rights. If distributing covered changes, review the
[pinned AGPL](https://github.com/jonesy827/pippin/blob/9c463a4e552c25d791b82309dc849d7d7c675acd/LICENSE)
§§4–6 and 13 for license and change notices, corresponding source, and the
source offer to remote users of qualifying modified programs. Process
separation alone does not settle these questions.

## Before distributing binaries

**Keep packages local until this review is complete.** The included
[notices](../THIRD_PARTY_NOTICES.md) cover Opus only.

1. Record exact build inputs, features and targets. Use
   `cargo tree --locked -e features` for each manifest, verbose link logs and the final library
   lists (`otool -L` on macOS or `readelf -d` on Linux). Include static and
   runtime-loaded code that a dynamic library list misses. Supply matching
   notices, licenses and source access for each artifact. Under
   [MPL §§3.1–3.4](https://www.mozilla.org/en-US/MPL/2.0/), preserve notices,
   keep covered source and modifications available under MPL, and tell
   recipients how to obtain that source when distributing executables.
2. **FFmpeg.** The Linux H.264 decoder links libavcodec and libavutil.
   Inspect each real library's `*_license()` and `*_configuration()`
   [API](https://ffmpeg.org/doxygen/trunk/group__lavc__core.html).
   The reviewed Linux libraries (63.24.100 and 61.19.100 respectively)
   both reported **GPL version 3 or later** with `--enable-gpl` and
   `--enable-version3`. Do not assume dynamic linking makes these LGPL.
   Either review the combined distribution under [GPLv3](https://github.com/FFmpeg/FFmpeg/blob/master/COPYING.GPLv3)
   and [Mozilla's larger-work guidance](https://www.mozilla.org/en-US/MPL/2.0/combining-mpl-and-gpl/),
   or rebuild against verified LGPL-compatible libraries and check the
   [applicable LGPL terms](https://github.com/FFmpeg/FFmpeg/blob/master/COPYING.LGPLv2.1)
   on notices, library replacement or relinking, and source for shipped
   libraries. Reject [nonfree builds](https://ffmpeg.org/doxygen/trunk/md_LICENSE.html).
   Review codec patents in the distribution jurisdictions separately.
   See [FFmpeg's legal guidance](https://ffmpeg.org/legal.html).
3. **Audio.** The Mac links `libopus.a` directly. Linux `opus 0.4.0`
   enables the bundled static codec in `opusic-sys 0.7.9`. Its package
   includes a CMake patch. Check the actual bundled tree and options.
   The reviewed Mac and bundled Linux copies match
   [Opus 1.6.1](https://ftp.osuosl.org/pub/xiph/releases/opus/opus-1.6.1.tar.gz)
   COPYING byte for byte. Include that notice with binaries and reverify it
   on upgrades or custom builds. See [Opus licensing](https://opus-codec.org/license/).
4. **Other native components.** Check [SDL3](https://www.libsdl.org/license.php)
   (zlib), [Cairo](https://www.cairographics.org/) (LGPL 2.1 or MPL 1.1),
   FreeType, fontconfig, Wayland, xkbcommon, Vulkan and optional desktop
   tools separately. Distinguish system prerequisites from libraries or
   resources actually included. The excluded helper uses
   [OpenSSL](https://openssl-library.org/source/license/). On macOS, check
   [Apple's SDK and distribution agreements](https://developer.apple.com/support/terms/)
   and undocumented display, Accessibility and lock interfaces for the
   intended channel. Local signing does not establish distribution rights.
