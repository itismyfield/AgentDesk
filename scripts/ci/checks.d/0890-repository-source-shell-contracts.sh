if run_check contracts "Repository source shell contracts"; then
bash tests/test_doc_path_refs.sh
bash tests/test_prompt_api_routes.sh
fi
