if run_check contracts "User feature map generation contract"; then
"$PYTHON" -m unittest tests.test_generate_user_feature_map
fi
