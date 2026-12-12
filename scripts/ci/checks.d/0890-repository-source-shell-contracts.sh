if run_check contracts "Repository source shell contracts"; then
bash tests/test_doc_path_refs.sh
bash tests/test_t5_post_terminal_user_boundary_5464.sh
bash tests/test_prompt_api_routes.sh
fi
