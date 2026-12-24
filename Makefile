COVERAGE ?= 90
SHELL := bash
TRIPLES := $(foreach arch,x86_64 aarch64,$(addprefix $(arch)-,unknown-linux-gnu unknown-linux-musl apple-darwin pc-windows-msvc))

.PHONY: check setup fmt lint test audit lock build sbom notices

check: lint test audit

setup:
	for tool in cargo-deny cargo-llvm-cov cargo-machete; do command -v $$tool > /dev/null || cargo install --locked $$tool; done

fmt:
	cargo clippy --workspace --all-targets --all-features --fix --allow-dirty --allow-staged
	cargo fmt --all

lint:
	@cargo --version | grep -qF "$$(sed -n 's/^channel = "\(.*\)"/\1/p' rust-toolchain.toml)" || { echo "cargo is not the one from rust-toolchain.toml. Put the directory of rustup first on the PATH." >&2; exit 1; }
	cargo fmt --all --check
	CARGO_BUILD_WARNINGS=deny cargo clippy --workspace --all-targets --all-features --locked
	CARGO_BUILD_WARNINGS=deny RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps --locked
	cargo machete

test:
	cargo llvm-cov --workspace --all-features --locked --fail-under-lines $(COVERAGE) $(if $(UNCOVERED),--ignore-filename-regex '$(UNCOVERED)')
	cargo test --workspace --all-features --doc --locked

audit: notices
	cargo deny check

lock:
	cargo update --workspace

build:
	cargo build --workspace --release --locked

notices:
	set -o pipefail; .github/shipped.sh | .github/notices.sh NOTICES

sbom:
	command -v cargo-cyclonedx > /dev/null || cargo install --locked cargo-cyclonedx
	mkdir -p dist
	for target in $(TRIPLES); do cargo cyclonedx --format json --spec-version 1.5 --target $$target --target-in-filename || exit 1; done
	set -o pipefail; built=$$(cargo tree --workspace --locked --edges normal,no-proc-macro $(addprefix --target ,$(TRIPLES)) --prefix none --format '{p}' | tr -d '\r' | awk 'NF { print $$1 "@" substr($$2, 2) }' | sort -u | jq -R . | jq -sc .) && find . -name 'hardfold_*.cdx.json' -not -path './dist/*' -not -path './target/*' -exec jq -s --argjson built "$$built" '(map(.components[]?) | unique_by(."bom-ref") | map(select(.name + "@" + .version | IN($$built[])))) as $$components | ([.[0].metadata.component."bom-ref"] + ($$components | map(."bom-ref"))) as $$refs | .[0] * {metadata: {properties: (map(.metadata.properties[]?) | unique)}, components: $$components, dependencies: (map(.dependencies[]?) | group_by(.ref) | map(select(.[0].ref | IN($$refs[])) | {ref: .[0].ref, dependsOn: (map(.dependsOn[]?) | unique | map(select(IN($$refs[]))))}))}' {} + > dist/hardfold.cdx.json
	find . -name '*.cdx.json' -not -path './dist/*' -not -path './target/*' -delete
	test -s dist/hardfold.cdx.json

-include project.mk
