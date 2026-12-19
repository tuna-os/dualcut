# v0.28.0 release bundle verification (2026-12-12)

Issue: [#344](https://github.com/tuna-os/dualcut/issues/344). Both release
assets install and launch. Each architecture was tested in its own clean
Flatpak user installation, using the README commands unchanged.

## Environment

- Host: x86_64 Linux, kernel 6.8.0-155-generic (gVisor sandbox), 12 CPUs.
- `flatpak 1.14.10` (user install, Debian bookworm; no root).
- GNOME runtime `org.gnome.Platform/{x86_64,aarch64}/51` from Flathub
  (runtime commit `8a9da6c33712`).
- GUI: Xvfb 1280x1024x24 with openbox.
- **aarch64 method: user-mode emulation (`qemu-aarch64-static 7.2.22`), not a
  native ARM runner or ARM VM.** `flatpak --arch=aarch64` selects the aarch64
  app and runtime, then runs the bundle's `/usr/lib/ld-linux-aarch64.so.1`
  under qemu-user. Rendering used `LIBGL_ALWAYS_SOFTWARE=1 GALLIUM_DRIVER=llvmpipe`.

## README commands vs. release assets

`https://github.com/tuna-os/dualcut/releases/latest/download/dualcut.flatpak`
and `.../dualcut-aarch64.flatpak` both return HTTP 200 and resolve to the
v0.28.0 assets. Names match the README commands verbatim. Downloads match the
GitHub release digests:

| Asset | SHA-256 | Size (bytes) |
| --- | --- | --- |
| `dualcut.flatpak` | `05050d17ce63a3313b04bc0db152d15c8d6f3eb855c54aa811e74a8fe7090985` | 56,726,336 |
| `dualcut-aarch64.flatpak` | `a9273eb37e8191e0109ea928d3077951ebc433b138f07ba82afd78f564435702` | 57,642,976 |

## Install

Run in separate clean `$HOME` directories; both exited 0 with
`Installation complete.`

```sh
curl -LO https://github.com/tuna-os/dualcut/releases/latest/download/dualcut.flatpak
flatpak install --user --reinstall -y dualcut.flatpak

curl -LO https://github.com/tuna-os/dualcut/releases/latest/download/dualcut-aarch64.flatpak
flatpak install --user --reinstall -y dualcut-aarch64.flatpak
```

| Arch | `flatpak info` version | Flatpak commit | Installed size |
| --- | --- | --- | --- |
| x86_64 | `org.tunaos.dualcut 0.28.0` | `ddfbb81f65c0435c4dc090f95523127801fc88cbfc5cd31cbd4f98d713a01b6b` | 144.6 MB |
| aarch64 | `org.tunaos.dualcut 0.28.0` | `31b0a34d9aa279e4b6c05d691772318ec69bd896951a9f6bd91cc0a8d51ec57e` | 191.4 MB |

`uname -m` inside the app sandbox returned `x86_64` and `aarch64`
respectively.

## Launch

x86_64 (native): `flatpak run org.tunaos.dualcut` stays running; GTK window
"Dualcut", 1120x700, rendered (625 distinct colors). Screenshot:
[evidence-v0.28.0-x86_64.png](evidence-v0.28.0-x86_64.png).

aarch64 (qemu-user):

```sh
flatpak run --arch=aarch64 --filesystem=/home/dev/work/root \
  --env=LIBGL_ALWAYS_SOFTWARE=1 --env=GALLIUM_DRIVER=llvmpipe \
  --command=/home/dev/work/root/usr/bin/qemu-aarch64-static org.tunaos.dualcut \
  /usr/lib/ld-linux-aarch64.so.1 \
  --library-path /app/lib:/usr/lib:/usr/lib/aarch64-linux-gnu /app/bin/dualcut
```

Reaches GTK window "Dualcut", 1120x700, rendered (625 distinct colors); first
paint took about 80 s under emulation and the app stayed up. Screenshot:
[evidence-v0.28.0-aarch64.png](evidence-v0.28.0-aarch64.png). The two
screenshots were taken in separate environments/sessions, so timeline widths
differ.

Non-fatal log lines on both: Mesa DRI3 warnings (no GPU), `IBUS-WARNING`
about `/var/lib/dbus/machine-id`, `ALSOFT ... PipeWire` (no audio server). No
`error:`, panic or crash line appeared.

## Limits

No native aarch64 hardware or ARM VM was available, so this shows the aarch64
binary installs, starts and renders, not ARM-native graphics or performance.
