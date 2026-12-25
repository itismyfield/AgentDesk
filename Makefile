export AGENTDESK_CODESIGN_IDENTITY ?=
export AGENTDESK_BUNDLE_ID ?=
TARGET := target/release/agentdesk

.PHONY: build clean docs-generated docs-generated-check

build:
	python3 scripts/build_token.py -- cargo build --release
	@set -eu; \
	if [ "$$(uname -s)" != Darwin ]; then exit 0; fi; \
	identity="$$AGENTDESK_CODESIGN_IDENTITY"; \
	bundle_id="$$AGENTDESK_BUNDLE_ID"; \
	details=$$(codesign -dvv "$(TARGET)" 2>&1) || details=; \
	signer=$$(printf '%s\n' "$$details" | sed -n 's/^Authority=//p' | head -1); \
	identifier=$$(printf '%s\n' "$$details" | sed -n 's/^Identifier=//p'); \
	if [ -n "$$signer" ] && \
		{ [ -z "$$identity" ] || [ "$$identity" = "$$signer" ]; } && \
		{ [ -z "$$bundle_id" ] || [ "$$bundle_id" = "$$identifier" ]; } && \
		printf '%s\n' "$$details" | grep -Eq 'flags=0x[[:xdigit:]]+\(([^)]*,)?runtime[,)]' && \
		codesign -v --strict "$(TARGET)"; then \
		echo "✓ Retained signature: $(TARGET)"; exit 0; \
	fi; \
	bundle_id="$${bundle_id:-org.agentdesk.cli}"; \
	case "$$bundle_id" in *[!A-Za-z0-9.-]*|[.-]*) echo "Invalid AGENTDESK_BUNDLE_ID" >&2; exit 1 ;; esac; \
	if [ -z "$$identity" ] || [ "$$identity" = "-" ]; then \
		if [ -n "$$signer" ]; then echo "Refusing to replace a certificate signature with ad-hoc signing" >&2; exit 1; fi; \
		codesign -s - --identifier "$$bundle_id" --force "$(TARGET)"; \
	else \
		codesign -s "$$identity" --options runtime --identifier "$$bundle_id" --force "$(TARGET)"; \
		details=$$(codesign -dvv "$(TARGET)" 2>&1); \
		signer=$$(printf '%s\n' "$$details" | sed -n 's/^Authority=//p' | head -1); \
		[ "$$signer" = "$$identity" ] || { echo "Signing identity did not match AGENTDESK_CODESIGN_IDENTITY" >&2; exit 1; }; \
	fi; \
	codesign -v --strict "$(TARGET)"; \
	echo "✓ Signed: $(TARGET)"

clean:
	cargo clean

docs-generated:
	python3 scripts/generate_inventory_docs.py

docs-generated-check:
	python3 scripts/generate_inventory_docs.py --check
