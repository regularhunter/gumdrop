Gumdrop
=======

<img src="data/icons/hicolor/scalable/apps/io.github.regularhunter.Gumdrop.svg">

Gumdrop is a lean gtk4 music player written in rust. It uses gstreamer for gapless audio playback 
with ReplayGain support. Forked from [Amberol](https://gitlab.gnome.org/World/amberol).

![Application screenshot](data/screenshots/gumdrop.png)


Why fork Amberol?
-----------------------------------

Amberol is an intentionally simple application. Gumdrop's goals are of a larger scope including 
persistent organization of large music libraries and integration with Last.fm. Gumdrop is intended 
for browsing large music collections, Amberol is not.

Building
-----------------------------------

Dependencies
```
- meson
- rustc
- cargo
- gtk4 >= 4.16.0
- glib2
- libadwaita-1 >= 1.7
- libpng
- gstreamer-1.0 >= 1.20
```

Recommended
```
- gnome-builder
```

Packaging
-----------------------------------

Anyone interested in packaging Gumdrop for your Linux distribution of choice may 
refer to [this reference RPM on OBS](https://build.opensuse.org/package/show/home:regularhunter:branches:GNOME:Apps/gumdrop). 
Gumdrop is packaged similar to Amberol with the addition of an openssl 
dependency for Last.fm connectivity.

Contributing
-----------------------------------

Please read the [contribution guide](./CONTRIBUTING.md) if you wish to report
and issue, fix a bug, or implement a new feature.

How to obtain debugging information
-----------------------------------

Run Gumdrop from your terminal using:

    RUST_BACKTRACE=1 RUST_LOG=gumdrop=debug flatpak run io.github.regularhunter.Gumdrop

to obtain a full debug log.

Code of Conduct
-----------------------------------

Gumdrop follows the GNOME project [Code of Conduct](./code-of-conduct.md). All
communications in project spaces such as the issue tracker are expected to follow it.

Why is it called "Gumdrop"?
-----------------------------------

The name is inspired by the [Lollypop](https://gitlab.gnome.org/World/lollypop) music player.

Copyright
-----------------------------------

© 2025 Hunter Wardlaw

Gumdrop is released under the terms of the GNU General Public License, either
version 3.0 or, at your option, any later version.
