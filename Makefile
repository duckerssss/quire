# Convenience wrapper around cargo. `make` builds the release binary.
PREFIX ?= $(HOME)/.local
BIN := target/release/mded

.PHONY: all build bench install uninstall clean

all: build

build:
	cargo build --release

bench: build
	python3 tools/bench.py $(BIN)

install: build
	install -Dm755 $(BIN) $(DESTDIR)$(PREFIX)/bin/mded
	install -Dm644 mded.desktop $(DESTDIR)$(PREFIX)/share/applications/mded.desktop

uninstall:
	rm -f $(DESTDIR)$(PREFIX)/bin/mded $(DESTDIR)$(PREFIX)/share/applications/mded.desktop

clean:
	cargo clean
