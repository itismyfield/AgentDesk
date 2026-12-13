if run_check contracts "User feature map generation contract"; then
# self-test-inputs: @user-feature-map
"$PYTHON" -m unittest tests.test_generate_user_feature_map
fi
