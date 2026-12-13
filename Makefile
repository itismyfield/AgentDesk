export AGENTDESK_CODESIGN_IDENTITY ?= -
export AGENTDESK_BUNDLE_ID ?= org.agentdesk.cli
TARGET := target/release/agentdesk

.PHONY: build clean docs-generated docs-generated-check

build:
	python3 scripts/build_token.py -- cargo build --release
	@if [ "$$AGENTDESK_CODESIGN_IDENTITY" = "-" ]; then \
		codesign -s - --identifier "$$AGENTDESK_BUNDLE_ID" --force "$(TARGET)"; \
	else \
		codesign -s "$$AGENTDESK_CODESIGN_IDENTITY" --options runtime --identifier "$$AGENTDESK_BUNDLE_ID" --force "$(TARGET)"; \
	fi
	@codesign -v "$(TARGET)" && echo "✓ Signed: $(TARGET)"

clean:
	cargo clean

docs-generated:
	python3 scripts/generate_inventory_docs.py

docs-generated-check:
	python3 scripts/generate_inventory_docs.py --check
