# Patches to DSD-neo

RFWatch builds DSD-neo from the pinned submodule `upstream/dsd-neo` (decision 10).
The Dockerfile applies every `*.patch` here, in name order, on top of that commit
(`patch -p1 --fuzz=0`), and the build fails if one doesn't apply exactly. These
patches are GPL-3.0-or-later like DSD-neo; the image's corresponding source is the
submodule commit plus this directory.

Rules (decision 40): a patch only when DSD-neo doesn't expose what RFWatch needs;
minimal and additive (new API keys, nothing renamed or changed in meaning); each
one says why at its top; each is offered upstream, and dropped once a release
that carries it is pinned.

| Patch | Pinned on | What and why | Upstream |
|---|---|---|---|
| `0001-api-event-rows-carry-rpt1-rpt2.patch` | v2.14.1 (`da2d7fd`) | API `event` rows gain `rpt1` and `rpt2`: the call's route (D-STAR RPT1/RPT2, YSF uplink/downlink) that DSD-neo already decodes into its call state (`route_text`) and prints, but kept off the API. A D-Star repeater's own callsign is in RPT1/RPT2 of every header, so RFWatch needs them to see its in-band ID (#66). Stores two 64-byte strings per event-history row and copies them where `tgt_str` is copied | To offer to arancormonk/dsd-neo as a PR (tracked in WA0RC/rfwatch#68) |

## On a submodule bump

1. `git -C upstream/dsd-neo checkout <new>` and try each patch:
   `patch -d upstream/dsd-neo -p1 --dry-run --fuzz=0 < patches/dsd-neo/<p>.patch`.
2. If upstream now carries the change, delete the patch and its row here.
3. Otherwise refresh it against the new commit (same content), and update "Pinned on".
4. Build the image; CI's `image-arm64` / `image-amd64` jobs run on any change here.
