if run_check guards "Python source quality"; then
"$PYTHON" -m scripts.ci.python_source_quality
fi
