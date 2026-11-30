"""Write attach TSV from a Git ref and the approved KE and DL census tables."""

from collections import defaultdict
from csv import DictReader
from hashlib import sha256
from subprocess import check_output
import sys


def item_end(code, item, delimiter, end_group):
    cursor = item.end()
    while token := delimiter.search(code, cursor):
        if token[0] == ";":
            return token.end()
        cursor = end_group(code, token.start())
        if token[0] == "{" and item["head"] not in {"const", "static", "type", "use"}:
            return cursor
    raise ValueError("no closing delimiter for attach item")


if __name__ == "__main__":
    from scripts import check_crate_cfg_test as gate
    from scripts.crate_split.vistool import use_leaf_names

    ref, *tables = sys.argv[1:]
    expected = defaultdict(set)
    for table in tables:
        with open(table, encoding="utf-8") as stream:
            for row in DictReader(stream, delimiter="\t"):
                expected[row["path"]].add((row["kind"], row["name"]))
    rows = []
    for path, wanted in sorted(expected.items()):
        source = check_output(["git", "show", f"{ref}:{path}"]).decode("utf-8")
        lines = {site.line for site in gate.file_findings(path, source) if site.kind == "cfg-test-item"}
        (code,), names = gate.blank_segments(source, {gate.COMMENT, gate.LITERAL}), set()
        for cfg in gate.CANDIDATE.finditer(code):
            if cfg["macro"] or source.count("\n", 0, cfg.start()) + 1 not in lines:
                continue
            start = gate.target_start(code, gate.end_group(code, code.index("[", cfg.start())))
            if not (item := gate.ITEM.match(code, start)):
                continue
            kind = item["head"]
            end = item_end(code, item, gate.HEADER_DELIMITER, gate.end_group)
            name = (",".join(sorted(use_leaf_names(code[start:end]))) if kind == "use"
                    else gate.KEY_TOKEN.search(code, item.end())[0])
            if (kind, name) in wanted:
                names.add((kind, name))
                rows.append("\t".join((path, kind, name, sha256(source[cfg.start():end].encode()).hexdigest())))
        if names != wanted:
            sys.exit(f"DESIGN_DELTA {path}: missing {sorted(wanted - names)}")
    if len(rows) != sum(map(len, expected.values())):
        sys.exit("DESIGN_DELTA multiple source items match a classified row")
    print("\n".join(sorted(rows)))
