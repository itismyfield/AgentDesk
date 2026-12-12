if run_check guards "User feature map static check"; then
# self-test-inputs: @user-feature-map
"$PYTHON" -m unittest tests.test_user_feature_map_static
fi
