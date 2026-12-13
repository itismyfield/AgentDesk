if run_check contracts "Scratch file guard"; then
FAIL=0
for scratch_file in plan.md scratch.md scratch.txt scratch.sh scratchpad.md scratchpad.txt scratchpad.sh sql_test.rs test_scratch.rs plan.txt pr-body.md pr_body.md test.sh test.sql verify.sh prs.json scratch.json scratchpad.json cargo_out.txt npm_output.log bun_output.txt; do
  if [ -f "$scratch_file" ]; then
    echo "ERROR: Scratch file detected in repository root: $scratch_file"
    FAIL=1
  fi
done
while IFS= read -r -d '' tracked_file; do
  scratch_basename=${tracked_file##*/}
  case "$scratch_basename" in
    pr-body.md|pr_body.md|prs.json|scratch.json|scratchpad.json|cargo_out.txt|npm_output.log|bun_output.txt)
      case "$tracked_file" in
        */*)
          echo "ERROR: Scratch file detected below repository root: $tracked_file"
          FAIL=1
          ;;
      esac
      ;;
  esac
done < <(git ls-files -z -- ':(glob)**/'{pr-body.md,pr_body.md,prs.json,scratch.json,scratchpad.json,cargo_out.txt,npm_output.log,bun_output.txt})
for scratch_file in scratch.sql scratchpad.sql scratch[._-]*.sql scratchpad[._-]*.sql test_scratch[._-]*.sql; do
  if [ -f "$scratch_file" ]; then
    echo "ERROR: Scratch SQL file detected in repository root: $scratch_file"
    FAIL=1
  fi
done
for scratch_file in scratch[._-]*.sh scratchpad[._-]*.sh test_scratch[._-]*.sh; do
  if [ -f "$scratch_file" ]; then
    echo "ERROR: Scratch shell file detected in repository root: $scratch_file"
    FAIL=1
  fi
done
for scratch_file in scratch[._-]*.md scratchpad[._-]*.md test_scratch[._-]*.md scratch[._-]*.txt scratchpad[._-]*.txt test_scratch[._-]*.txt scratch[._-]*.rs scratchpad[._-]*.rs test_scratch[._-]*.rs test_*.rs test_*.py test_*.js test_*.json; do
  if [ -f "$scratch_file" ]; then
    echo "ERROR: Scratch file detected in repository root: $scratch_file"
    FAIL=1
  fi
done
if [ "$FAIL" -ne 0 ]; then
  exit "$FAIL"
fi
"$PYTHON" -m unittest tests.test_ci_check_0720_scratch_file_guard
fi
