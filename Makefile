.PHONY: all build check test clippy fmt doc clean install publish publish-dry-run schema schema-check doc-pins site-serve site-build site-lint site-check

# Default target
all: check test

# Build all crates
build:
	cargo build --workspace

# Build release
build-release:
	cargo build --workspace --release

# Type check
check:
	cargo check --workspace

# Run tests
test:
	cargo test --workspace

# Run clippy
clippy:
	cargo clippy --workspace -- -D warnings

# Format code
fmt:
	cargo fmt --all

# Check formatting
fmt-check:
	cargo fmt --all -- --check

# Generate documentation
doc:
	cargo doc --workspace --no-deps

# Open documentation in browser
doc-open:
	cargo doc --workspace --no-deps --open

# Clean build artifacts
clean:
	cargo clean

# Install CLI locally
install:
	cargo install --locked --path crates/arch-lint-cli

# Regenerate the committed JSON Schema (issue #16). Runs through `cargo run`
# rather than invoking `./target/debug/arch-lint` directly, since a
# `CARGO_TARGET_DIR` override would leave that path empty; `--bin arch-lint`
# is required because `cargo-arch-lint` shares the same `main.rs`, so `cargo
# run` cannot otherwise pick a default binary.
schema:
	cargo run -q -p arch-lint-cli --locked --bin arch-lint -- schema --out schema/arch-lint.schema.json

# Verify the committed JSON Schema has not drifted from the code: regenerate
# into a temp file and diff it against schema/arch-lint.schema.json byte for
# byte. Exits 1 (via diff) on drift. The temp file is removed on both
# outcomes, success and drift alike.
schema-check:
	cargo run -q -p arch-lint-cli --locked --bin arch-lint -- schema --out target/arch-lint.schema.json.check
	diff schema/arch-lint.schema.json target/arch-lint.schema.json.check; status=$$?; rm -f target/arch-lint.schema.json.check; exit $$status

# Move the docs' release-tag pins to the workspace version (issue #31).
# The rule is the module doc of crates/arch-lint-cli/tests/doc_pins.rs.
doc-pins:
	cargo test -q -p arch-lint-cli --locked --test doc_pins -- --ignored --nocapture write_doc_pins

# Run all CI checks
preflight: fmt-check clippy test

# Publish dry-run (all crates in dependency order)
publish-dry-run:
	cargo publish -p arch-lint-macros --dry-run
	cargo publish -p arch-lint-core --dry-run
	cargo publish -p arch-lint-rules --dry-run
	cargo publish -p arch-lint-ts --dry-run
	cargo publish -p arch-lint --dry-run
	cargo publish -p arch-lint-cli --dry-run

# Publish to crates.io (all crates in dependency order)
# Note: Run `cargo login` first if not already logged in
publish:
	cargo publish -p arch-lint-macros
	sleep 30  # Wait for crates.io to index
	cargo publish -p arch-lint-core
	sleep 30
	cargo publish -p arch-lint-rules
	sleep 30
	cargo publish -p arch-lint-ts
	sleep 30
	cargo publish -p arch-lint
	sleep 30
	cargo publish -p arch-lint-cli

# Bump version (usage: make bump-version VERSION=0.2.0)
# Updates [workspace.package].version and the internal crate versions in
# [workspace.dependencies]. Portable across GNU and BSD sed.
bump-version:
ifndef VERSION
	$(error VERSION is required. Usage: make bump-version VERSION=0.2.0)
endif
	@echo "Bumping version to $(VERSION)"
	sed -i.bak \
		-e 's/^version = ".*"/version = "$(VERSION)"/' \
		-e 's/^\(arch-lint[a-z-]* = { path = "[^"]*", version = "\)[^"]*"/\1$(VERSION)"/' \
		Cargo.toml
	rm -f Cargo.toml.bak
	cargo check --workspace
	$(MAKE) doc-pins
	@echo "Version bumped to $(VERSION). Don't forget to commit!"

# The project site (site/, Hugo and the Hextra theme). The tool versions are
# in mise.toml; site/README.md says where the pages come from.
# Go runs the declared toolchain rather than downloading another.
site-serve:
	cd site && GOTOOLCHAIN=local HUGO_ENVIRONMENT=development hugo server --buildDrafts

# Build the site into site/public. The one way to make the site's output:
# `site-check` and the `pages` workflow both run it, and differ only in
# BASE_URL. Hextra lets search engines index the pages only in the production
# environment, so it is set here rather than left to the caller's environment.
site-build:
	cd site && GOTOOLCHAIN=local HUGO_ENVIRONMENT=production hugo --gc --minify $(if $(BASE_URL),--baseURL "$(BASE_URL)")

# Vale on every Markdown file of site/ that Git tracks or would track (a new
# page not yet added included): the pages written in site/content, WRITING.md
# and README.md. The pages made from docs/ are not among them. `.vale.ini`
# says how each is read; WRITING.md has the rules. Vale itself exits non-zero
# only on an error, so the recipe also fails when Vale prints any alert: a
# warning stops the gate too.
site-lint:
	cd site && vale sync && \
	  out=$$(vale --output=line $$(git ls-files --cached --others --exclude-standard -- '*.md')); \
	  status=$$?; \
	  if [ -n "$$out" ]; then printf '%s\n' "$$out"; fi; \
	  [ $$status -eq 0 ] && [ -z "$$out" ] && echo "vale: no alerts"

# The site's gate: it builds, and its words pass Vale. The `site` job of CI
# runs it.
site-check: site-build site-lint

# Show help
help:
	@echo "Available targets:"
	@echo "  all            - Run check and test (default)"
	@echo "  build          - Build all crates"
	@echo "  build-release  - Build all crates in release mode"
	@echo "  check          - Type check all crates"
	@echo "  test           - Run all tests"
	@echo "  clippy         - Run clippy lints"
	@echo "  fmt            - Format code"
	@echo "  fmt-check      - Check code formatting"
	@echo "  doc            - Generate documentation"
	@echo "  doc-open       - Generate and open documentation"
	@echo "  clean          - Clean build artifacts"
	@echo "  install        - Install CLI locally"
	@echo "  preflight      - Run all Preflight checks"
	@echo "  publish-dry-run- Test publishing without uploading"
	@echo "  publish        - Publish all crates to crates.io"
	@echo "  bump-version   - Bump version (VERSION=x.y.z required)"
	@echo "  doc-pins       - Move docs' release-tag pins to the workspace version"
	@echo "  site-serve     - Serve the project site locally (site/README.md)"
	@echo "  site-build     - Build the project site into site/public"
	@echo "  site-lint      - Run Vale on the site's own pages (site/WRITING.md)"
	@echo "  site-check     - site-build and site-lint, as the CI site job runs them"
	@echo "  help           - Show this help"
