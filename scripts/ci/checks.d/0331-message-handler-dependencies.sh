if run_check guards "Message handler feature dependencies (#11788)"; then
"$PYTHON" -m unittest tests.test_message_handler_dependencies
fi
