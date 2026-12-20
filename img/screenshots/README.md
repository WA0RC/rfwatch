# Screenshots

| Desktop, dark (1280×800) | Desktop, light |
|---|---|
| ![Desktop, dark](dashboard-desktop.png) | ![Desktop, light](dashboard-desktop-light.png) |

| Phone: overview | Phone: last heard (DMR) | Phone: receiver | Phone: last heard (YSF) |
|---|---|---|---|
| ![Phone, overview](dashboard-mobile.png) | ![Phone, last heard](dashboard-mobile-heard.png) | ![Phone, receiver](dashboard-mobile-receiver.png) | ![Phone, YSF](dashboard-mobile-heard-ysf.png) |

Several channels on one dongle (`?channel=ferro-2w` selected; the switcher only appears with more than one channel):

| Desktop, dark (1280 wide, full page) | Desktop, light | Phone: overview | Phone: last heard |
|---|---|---|---|
| ![Multi-channel desktop, dark](dashboard-desktop-multichannel.png) | ![Multi-channel desktop, light](dashboard-desktop-multichannel-light.png) | ![Multi-channel phone](dashboard-mobile-multichannel.png) | ![Multi-channel phone, last heard](dashboard-mobile-multichannel-heard.png) |

Regenerate with `ENGINE=podman scripts/screenshots.sh --fixture` (recorded test-bed data) or
`scripts/screenshots.sh <image>` (synthetic recording); see CAPTURED.md for when and from what.
