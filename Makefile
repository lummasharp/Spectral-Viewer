# Build and install Spectral Viewer on Linux and other freedesktop systems.
#
#   make                                 # optimized build
#   sudo make install                    # into /usr/local
#   make install PREFIX=$HOME/.local     # just for you, no root needed
#   make uninstall [PREFIX=...]

PREFIX  ?= /usr/local
DESTDIR ?=
CARGO   ?= cargo

BINDIR  := $(DESTDIR)$(PREFIX)/bin
DATADIR := $(DESTDIR)$(PREFIX)/share
APPID   := io.github.lummasharp.SpectralViewer
ICONS   := $(wildcard packaging/linux/icons/hicolor/*/apps/spectral-viewer.*)

.PHONY: all build test install uninstall clean

all: build

build:
	$(CARGO) build --release --locked

test:
	$(CARGO) test --locked

install:
	install -Dm755 target/release/spectral-viewer $(BINDIR)/spectral-viewer
	install -Dm644 packaging/linux/spectral-viewer.desktop $(DATADIR)/applications/spectral-viewer.desktop
	install -Dm644 packaging/linux/$(APPID).metainfo.xml $(DATADIR)/metainfo/$(APPID).metainfo.xml
	install -Dm644 LICENSE $(DATADIR)/licenses/spectral-viewer/LICENSE
	@for icon in $(ICONS); do \
		dest="$(DATADIR)/icons/$${icon#packaging/linux/icons/}"; \
		install -Dm644 "$$icon" "$$dest"; \
	done
	-@[ -z "$(DESTDIR)" ] && command -v update-desktop-database >/dev/null && update-desktop-database -q $(DATADIR)/applications || true
	-@[ -z "$(DESTDIR)" ] && command -v gtk-update-icon-cache >/dev/null && gtk-update-icon-cache -qtf $(DATADIR)/icons/hicolor || true

uninstall:
	rm -f $(BINDIR)/spectral-viewer
	rm -f $(DATADIR)/applications/spectral-viewer.desktop
	rm -f $(DATADIR)/metainfo/$(APPID).metainfo.xml
	rm -rf $(DATADIR)/licenses/spectral-viewer
	rm -f $(DATADIR)/icons/hicolor/*/apps/spectral-viewer.png $(DATADIR)/icons/hicolor/scalable/apps/spectral-viewer.svg

clean:
	$(CARGO) clean
