# Convenience wrapper around cargo. `make` builds the release binary.
PREFIX ?= $(HOME)/.local
BIN := target/release/quire

.PHONY: all build bench install uninstall clean

all: build

build:
	cargo build --release

bench: build
	python3 tools/bench.py $(BIN)

install: build
	install -Dm755 $(BIN) $(DESTDIR)$(PREFIX)/bin/quire
	install -Dm644 quire.desktop $(DESTDIR)$(PREFIX)/share/applications/quire.desktop

uninstall:
	rm -f $(DESTDIR)$(PREFIX)/bin/quire $(DESTDIR)$(PREFIX)/share/applications/quire.desktop

clean:
	cargo clean
