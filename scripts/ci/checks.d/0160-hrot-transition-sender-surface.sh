if run_check guards "hrot transition sender surface"; then
"$PYTHON" scripts/check_hrot_sender_surface.py
"$PYTHON" -m unittest tests.test_hrot_sender_surface
fi
