import argparse
import collections
import csv
import difflib
import hashlib
import re
from pathlib import Path
import subprocess

from tree_sitter import Language, Parser
import tree_sitter_rust

BASE = '15e43e494a5ff27300fa266bb42cb092c8519346'
ROOT = 'src/services/discord/router'
SAMPLE_SHA = '34de377edc804d8e74633eb972e4ce1fc3f6c8bf4a4ff6bcf8522b6d2dc41ee1'
PARSER = Parser(Language(tree_sitter_rust.language()))
SELECTOR = b'crate::services::discord::router::router_sample_mutation'
HELPER = b'''
fn router_sample_mutation(cases: &[u16]) -> u16 {
    use std::io::Write;
    use std::sync::{Mutex, OnceLock};
    static ID: OnceLock<u16> = OnceLock::new();
    static TRACE: OnceLock<Option<Mutex<(std::fs::File, [bool; 261])>>> = OnceLock::new();
    if let Some(trace) = TRACE.get_or_init(|| {
        std::env::var_os("ROUTER_SAMPLE_HITS").map(|path| {
            let file = std::fs::OpenOptions::new().create(true).append(true).open(path).unwrap();
            Mutex::new((file, [false; 261]))
        })
    }) {
        let mut trace = trace.lock().unwrap();
        for &id in cases {
            if !trace.1[usize::from(id)] {
                trace.0.write_all(format!("{id}\n").as_bytes()).unwrap();
                trace.1[usize::from(id)] = true;
            }
        }
    }
    *ID.get_or_init(|| std::env::var("MUT_ID").map_or(0, |id| id.parse().expect("numeric MUT_ID")))
}
'''

def blob(revision, path):
    return subprocess.check_output(['git', 'show', f'{revision}:{path}'])

def parse(source):
    return PARSER.parse(source).root_node

def enclosing_function_body(node, start, end):
    while node is not None:
        if node.type == 'function_item':
            body = node.child_by_field_name('body')
            if body and body.start_byte < start < end < body.end_byte:
                return body
        node = node.parent
    raise ValueError(f'outside a function: {start}, {end}')

def edit(source, start, end, replacement):
    return source[:start] + replacement + source[end:]

def group_by_file(sample_path):
    assert hashlib.sha256(sample_path.read_bytes()).hexdigest() == SAMPLE_SHA
    by_file = collections.defaultdict(list)
    with sample_path.open() as sample_file:
        sample = csv.DictReader(sample_file, delimiter='\t', quoting=csv.QUOTE_NONE)
        for i, row in enumerate(sample, 1):
            assert row['seed'] == '8463'
            path, line = row['file:line'].rsplit(':', 1)
            by_file[path].append((i, int(line), row['original'].encode(), row['replacement'].encode()))
    assert sum(map(len, by_file.values())) == 260
    return by_file

def mutations(path, rows, revision, excluded):
    base_lines = blob(BASE, path).splitlines(keepends=True)
    source = blob(revision, path)
    lines = source.splitlines(keepends=True)
    mapping = {}
    for tag, a, b, c, d in difflib.SequenceMatcher(None, base_lines, lines, autojunk=False).get_opcodes():
        if tag == 'equal':
            mapping.update(zip(range(a, b), range(c, d)))
    root = parse(source)
    assert not root.has_error, path
    functions = collections.defaultdict(list)
    edits = []
    extras = b''
    for i, original_line, old, new in rows:
        row = mapping[original_line - 1]
        assert lines[row].count(old) == 1, (path, row, old)
        start = sum(map(len, lines[:row])) + lines[row].index(old)
        end = start + len(old)
        if i in excluded:
            print(i, path, original_line, row + 1, 'unviable', excluded[i], sep='\t')
            continue
        standalone = edit(source, start, end, new)
        assert not parse(standalone).has_error, (i, path, original_line)
        if i == 161:
            edits.append((start, end, b'sample_checkpoint_waits'))
            extras += b'''
fn sample_checkpoint_waits(origin: ChannelId) -> bool {
    match ''' + SELECTOR + b'''(&[161, 162]) {
        161 => false,
        162 => true,
        _ => super::checkpoint_waits_for_admission(origin),
    }
}
'''
        elif i == 70:
            # Keep one concrete async block behind hold_live's opaque return type.
            replacement = b'(match ' + SELECTOR + b'(&[70]) { 70 => { ' + new + b' }, _ => { ' + old + b' } })'
            edits.append((start, end, replacement))
        elif i != 162:
            node = root.descendant_for_byte_range(start, end)
            body = enclosing_function_body(node, start, end)
            a, b = body.start_byte, body.end_byte
            functions[a, b].append((i, standalone[a:b+len(new)-len(old)]))
        print(i, path, original_line, row + 1, 'selected', '', sep='\t')
    for (a, b), alternatives in functions.items():
        original = source[a:b]
        arms = [
            str(i).encode() + b' => { /* sample case ' + str(i).encode() + b' */\n' + body[1:-1] + b'\n},\n'
            for i, body in alternatives
        ]
        fallback = b'_ => {' + original[1:-1] + b'},'
        ids = ', '.join(str(i) for i, _ in alternatives).encode()
        edits.append((a, b, b'{\nmatch ' + SELECTOR + b'(&[' + ids + b']) {\n' + b''.join(arms) + fallback + b'\n}\n}'))
    last = len(source)
    for start, end, replacement in sorted(edits, reverse=True):
        assert end <= last
        source = edit(source, start, end, replacement)
        last = start
    result = source + extras
    assert not parse(result).has_error, path
    return result

def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('revision')
    parser.add_argument('destination', type=Path)
    parser.add_argument('--sample', type=Path, default=Path(__file__).with_name('sample.tsv'))
    parser.add_argument('--excluded', type=Path)
    args = parser.parse_args()
    excluded = {}
    if args.excluded:
        for line in args.excluded.read_text().splitlines():
            if line:
                i, reason = line.split(maxsplit=1)
                excluded[int(i)] = reason
    print('id', 'path', 'original_line', 'current_line', 'status', 'reason', sep='\t')
    for path, rows in group_by_file(args.sample).items():
        destination = args.destination / path
        destination.parent.mkdir(parents=True, exist_ok=True)
        destination.write_bytes(mutations(path, rows, args.revision, excluded))
    path = f'{ROOT}/mod.rs'
    (args.destination / path).write_bytes(blob(args.revision, path) + HELPER)

if __name__ == '__main__':
    main()
