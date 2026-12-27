if run_check contracts "Repository source shell contracts"; then
# serial-group: generated-docs
bash tests/test_prompt_api_routes.sh
fi
