#!/usr/bin/env python3
"""Smells census, and a ratchet on it: no change adds an undeclared smell.

One report of the smells the cleanup removes, and a ratchet on each, so a
removed smell cannot come back. The scope is the unsafe census's: every .rs
file in a Cargo package, credited to its nearest package
(tools/lib/unsafe_census.py, whose sites the ratchet holds too).

What counts, summed over the workspace (`report` shows each crate's share):
  allows      lint names in `allow(...)` attributes that are dead_code, the
              unused group, or an unused_* lint (one per name), and in
              `expect(...)` attributes that give no `reason`
  todos       TODO, FIXME, XXX and HACK in comments
  long_files  non-test Rust and Romacs's own Lisp files over LONG_FILE_LINES
              lines (tools/lib/long_files.py): no new file may cross the limit,
              and no file already over it may grow
  unsafe_sites, unsafe_undocumented
              unsafe sites, and those without a SAFETY: comment
              (tools/lib/unsafe_census.py says what annotates a site)
  lint L      every rustc and Clippy warning of `cargo clippy --workspace
              --all-targets -- -W clippy::pedantic`, each distinct diagnostic
              once, however many targets compile its code. Lints are capped
              at warn, so a deny-by-default lint is counted rather than
              stopping the count.
  legacy_primitives  primitives lib.rs registers through its own enum, the
              second route beside `defsubr!` (tools/lib/primitive_index.py)
  primitives_outside_prims  `defsubr! { name = ... }` declarations outside
              PRIMS (the harness's own tests and probes)
  vm_replacements  places in the engine's modules (ENGINE), outside tests,
              that make a `Vm`, `Mutator` or `Registers` or swap, replace or take one:
              a register capability would then outlive its file, which no
              type prevents (lisp-speed.md §13.6 I6). No declaration.
  generated   tracked files outside GNU's own trees and crates/vendor/ whose
              first lines say a tool wrote them: GNU's recordings and imports
              from outside sources, kept with their recorder
              (tools/lib/generated_files.py keeps what our tools make from the
              sources out of git); Cargo's lockfiles aside. A list: a new entry
              is a rise.
  long_functions  functions of Romacs's own Lisp over LONG_FUNCTION_LINES code
              lines (tools/lib/lisp_functions.py says what a code line is). A
              rise in their number fails, and so does one already over that
              grows.
  long_rust_functions  the same of the workspace's non-test Rust over 50 code
              lines, and its floors: unwrap()/expect( calls and unsafe sites
              with no SAFETY comment (tools/lib/rust_functions.py).

A deliberate new instance is declared where it occurs, and a declared one is
not counted:
  a lint      `#[expect(LINT, reason = "...")]` on the item; rustc warns once
              the lint no longer fires, so a declaration cannot go stale
  an allow    the same `expect`, with its reason
  a TODO      names its tracker issue: `TODO(#N)` or `TODO(repo#N)`
  an unsafe site  `UNSAFE(reason)` beside its SAFETY: comment
  a long file, a primitive outside PRIMS, a generated file, a long function
              `SMELL(long-file): reason` in a comment of the file,
              `SMELL(primitive): reason` in the comment lines directly above
              the `defsubr!`, `SMELL(generated): reason` in the file's first
              lines, `SMELL(long-function): reason` in the comment lines
              directly above the definition
An undocumented unsafe site and a legacy primitive have no declaration.

check holds a tree to its merge-base with BASE (--base, else $ROMACS_BASE,
else beta): a count fails when it is above what the same count measures on
the merge-base's tree, both counted by this code. A change answers for what it
adds and for nothing else; a drop needs no record, and nothing is stored in
the tree. Two rules hold whatever the merge-base had: every top-level entry
is named in the Top level section of ARCHITECTURE.md, and every workspace
member lives under crates/.

The merge-base is measured once and kept (`base_counts`), under
$ROMACS_SMELLS_CACHE, else $XDG_CACHE_HOME/romacs/smells: one file per tree,
counting code and Clippy version, and one kept checkout to measure in. A clean
tree's own counts are kept too, so the merge-base of a later branch is usually
there already.

With ROMACS_CLIPPY_TARGET_DIR set, clippy builds each checkout in its own
tree there and writes the checkout's path into the tree's `checkout` file;
`prune` removes the trees whose checkout no longer exists.

check-functions holds the long functions alone, Lisp and Rust, and the Rust
floors, the merge-base's read from git's objects: no checkout and no build,
so tools/dev-check runs it.

usage: smells.py check [--base REV] [--root ROOT] [--clippy-json FILE]
       smells.py check-functions [--base REV] [--root ROOT]
       smells.py report [--root ROOT] [--clippy-json FILE]
       smells.py prune   (removes the clippy trees under $ROMACS_CLIPPY_TARGET_DIR whose checkout is gone)
"""
import argparse
import fcntl
import hashlib
import json
import os
import functools
import re
import shutil
import subprocess
import sys
import tomllib
from collections import Counter
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import lisp_functions  # noqa: E402
import long_files  # noqa: E402
import rust_functions  # noqa: E402
import primitive_index  # noqa: E402
import unsafe_census  # noqa: E402

LONG_FILE_LINES = long_files.LONG_FILE_LINES
CRATE_SMELLS = ('allows', 'todos', 'long_files')
TOTAL_CRATE_SMELLS = ('allows', 'todos')
GNU_TREES = ('test/gnu/test/', 'etc/')
GENERATED_LIST = 'lisp/GENERATED'
LOCKFILE = 'Cargo.lock'
ARCHITECTURE = 'ARCHITECTURE.md'
GENERATED = re.compile(r'(?i)\b(?:generated by|do not edit|auto-?generated)\b|@generated\b')
COUNTING = ('smells.py', 'unsafe_census.py', 'primitive_index.py', 'lisp_functions.py',
            'rust_functions.py', 'long_files.py')
# What a Rust functions census depends on beside the tree: no Clippy, so its
# merge-base is measured from git's objects and kept apart (`rust_base`).
RUST_COUNTING = ('rust_functions.py', 'unsafe_census.py', 'lisp_functions.py', 'long_files.py')
PRIMS = 'crates/romacs-vm/src/prims/'
ALLOW = re.compile(r'\b(allow|expect)\s*\(([^)]*)\)')
ALLOWED_LINT = re.compile(r'(?<![:\w])(?:dead_code|unused(?:_\w+)?)\b')
REASON = re.compile(r'\breason\s*=')
TODO = re.compile(r'\b(?:TODO|FIXME|XXX|HACK)\b(?!\([\w.-]*#\d+\))')
DEFSUBR = re.compile(r'\bdefsubr\s*!\s*\{\s*name\s*=')
ENGINE = re.compile(r'crates/romacs-vm/src/(?:threaded\w*|traversal)\.rs')
TEST_FILE = re.compile(r'_tests?\.rs$')
CFG_TEST = re.compile(r'#\s*\[\s*cfg\s*\(\s*test\s*\)\s*\]')
# A place that holds a VM, its register file or its mutator's context: a
# field path, its segments plain names or a parenthesized dereference
# (`(*vm).mutator`), behind an optional `&mut` and `*`.
PLACE = (r'(?:&\s*mut\s+)?\*?\s*(?:(?:\w+|\(\s*\*\s*[\w.]+\s*\))\s*\.\s*)*'
         r'(?:vm|stack|mutator|mutator_rest)')
VM_REPLACEMENT = re.compile(
    r'\b(?:Vm|Registers|Mutator|MutatorRest)\s*::\s*(?:new|default)\b'
    r'|\bmem\s*::\s*(?:swap|replace|take)\s*\(\s*' + PLACE + r'\s*[,)]'
    r'|\*\s*(?:[\w.]*\.)?vm\s*=(?!=)'
    # The mutator holds the register file (`Mutator::stack`), its rest the
    # parked engines and their code: replacing either whole drops what the
    # engine's raw pointers name too.
    r'|\.mutator(?:_rest)?\s*=(?!=)')
CLIPPY = ('cargo', 'clippy', '--locked', '--offline', '--workspace', '--all-targets',
          '--message-format=json', '--', '-W', 'clippy::pedantic', '--cap-lints', 'warn')
# How each count's new instance is declared where it occurs, for the failure.
DECLARE = {
    'allows': 'declare it as `#[expect(LINT, reason = "...")]`',
    'todos': 'name its tracker issue: `TODO(#N)`',
    'long_files': 'declare it with `SMELL(long-file): reason` in a comment of the file',
    'unsafe_sites': 'declare it with `UNSAFE(reason)` beside its SAFETY: comment',
    'unsafe_undocumented': 'put a `// SAFETY:` comment on the line above its `unsafe`',
    'legacy_primitives': f'declare it with `defsubr!` in {PRIMS}',
    'primitives_outside_prims': 'declare it with `SMELL(primitive): reason` in the comment lines above it',
    'vm_replacements': 'remove it: the engine never makes or swaps a `Vm`, its `Mutator` or its `Registers`',
    'lint': 'declare it as `#[expect({}, reason = "...")]` on the item',
}


def smell_marks(text, kind):
    """Whether TEXT declares a smell of KIND: `SMELL(KIND): reason`."""
    return re.search(rf'\bSMELL\({re.escape(kind)}\):[ \t]*\S', text) is not None


def allowed_names(code):
    """The dead or unused lint names CODE allows, or expects without a reason."""
    return sum(len(ALLOWED_LINT.findall(m[2])) for m in ALLOW.finditer(code)
               if m[1] == 'allow' or not REASON.search(m[2]))


def file_smells(src, long_file_lines=LONG_FILE_LINES):
    """SRC's undeclared smells, and how many primitives it declares undeclared."""
    code, comments, _ = unsafe_census.lex(src)
    notes = '\n'.join(text for _, _, text in comments)
    long = long_files.non_test_lines(src, code) > long_file_lines and not smell_marks(notes, 'long-file')
    _, note = unsafe_census.annotator(src, code, comments)
    primitives = sum(not smell_marks(note(m.start()), 'primitive') for m in DEFSUBR.finditer(code))
    smells = Counter(allows=allowed_names(code), todos=sum(len(TODO.findall(text)) for _, _, text in comments),
                     long_files=int(long))
    return smells, primitives


def without_tests(code):
    """CODE, comments and literals already blank, with every `#[cfg(test)]`
    item blanked too: from the attribute to its block's close or its `;`."""
    out = list(code)
    for m in CFG_TEST.finditer(code):
        end = m.end()
        while end < len(code) and code[end] not in '{;':
            end += 1
        depth = 0
        while end < len(code):
            depth += {'{': 1, '}': -1}.get(code[end], 0)
            end += 1
            if depth == 0:
                break
        for i in range(m.start(), end):
            if out[i] != '\n':
                out[i] = ' '
    return ''.join(out)


def vm_replacements(src):
    """The lines of SRC, an engine module, that make or replace a `Vm`, its
    `Mutator` or `MutatorRest`, or its `Registers` outside tests
    (`vm_replacements` above)."""
    code = without_tests(unsafe_census.lex(src)[0])
    starts = [m.start() for m in VM_REPLACEMENT.finditer(code)] + list(swapped_seconds(code))
    return sorted(code.count('\n', 0, at) + 1 for at in starts)


SWAP = re.compile(r'\bmem\s*::\s*swap\s*\(')
CLOSES = re.compile(r'\s*\)')
# A replaceable place, the whole of a swap's second operand.
REPLACEABLE = re.compile(PLACE)


def swapped_seconds(code):
    """Where each `mem::swap` in CODE names a replaceable second operand: the
    whole text after its last top-level comma, up to the call's closing
    parenthesis, a trailing comma dropped (the first operand is
    VM_REPLACEMENT's). Only that comma splits, so a generic argument's comma
    earlier in the call does not."""
    for m in SWAP.finditer(code):
        depth, comma = 0, m.end() - 1
        for i in range(m.end(), len(code)):
            c = code[i]
            if c in '([{':
                depth += 1
            elif c in ')]}' and depth:
                depth -= 1
            elif c == ',' and depth == 0 and not CLOSES.match(code, i + 1):
                comma = i
            elif c == ')':
                if REPLACEABLE.fullmatch(code[comma + 1:i].strip().rstrip(',').strip()):
                    yield m.start()
                break


def crate_census(root, long_file_lines=LONG_FILE_LINES):
    """({crate: Counter of CRATE_SMELLS}, [(lines, path)] of undeclared long files,
    {path outside PRIMS: undeclared primitives it declares})."""
    counts, long, strays = {}, [], {}
    for crate, name, src in unsafe_census.rust_sources(root):
        smells, declares = file_smells(src, long_file_lines)
        counts.setdefault(crate, Counter()).update(smells)
        if smells['long_files']:
            long.append((len(src.splitlines()), name))
        if declares and not name.startswith(PRIMS):
            strays[name] = declares
    return counts, sorted(long, reverse=True), strays


def place(root, span):
    """SPAN's (file, line, column), the file relative to ROOT when inside it, so the
    aliases rustc prints for one file (`tests/../src/x.rs`, absolute and relative
    build scripts) are one place."""
    path = os.path.normpath(os.path.join(root, span['file_name']))
    inside = os.path.relpath(path, root)
    return (path if inside.startswith('..') else inside, span['line_start'], span['column_start'])


def call_site(span):
    """The outermost macro call SPAN expands from, or SPAN itself."""
    while span.get('expansion'):
        span = span['expansion']['span']
    return span


def lint_census(root, lines):
    """{crate: Counter of lint codes} from cargo's JSON message LINES. A warning is
    its lint, message and primary spans, each with the call site it was expanded
    from, so one warning compiled by two targets counts once and a warning inside
    a shared macro counts once per call. LINES must end in a successful build."""
    root = os.path.realpath(root)
    dirs = {Path(root, d).resolve(): n for d, n in unsafe_census.packages(root).items()}
    vendor = Path(root, unsafe_census.VENDOR).resolve()
    seen, counts, finished = set(), {}, False
    for line in lines:
        if not line.startswith('{'):
            continue
        message = json.loads(line)
        diagnostic = message.get('message') or {}
        finished = message.get('reason') == 'build-finished' and message.get('success') is True
        if message.get('reason') != 'compiler-message' or diagnostic.get('level') != 'warning' \
                or not diagnostic.get('code') or Path(message['manifest_path']).resolve().is_relative_to(vendor):
            continue
        spans = tuple(sorted((place(root, s), place(root, call_site(s)))
                             for s in diagnostic['spans'] if s['is_primary']))
        key = (diagnostic['code']['code'], diagnostic['message'], spans)
        if key in seen:
            continue
        seen.add(key)
        crate = dirs.get(Path(message['manifest_path']).parent.resolve(), '?')
        counts.setdefault(crate, Counter())[key[0]] += 1
    if not finished:
        raise ValueError('the clippy messages do not end in a successful build; '
                         'a failed or cut-off build counts nothing')
    return counts


# The files in a checkout's clippy tree that name the checkout and the
# device of the directory holding it: the tree lives as long as that path
# does on that device.
OWNER = 'checkout'
DEVICE = 'device'


def clippy_tree(base, root):
    """ROOT's clippy target under BASE: one per checkout, named by its path."""
    return Path(base) / hashlib.sha1(str(Path(root).resolve()).encode()).hexdigest()[:12]


def owner(tree):
    """(the checkout TREE records, exactly as written, and the device of the
    directory that held it), or None."""
    try:
        return (tree / OWNER).read_bytes().decode(), int((tree / DEVICE).read_text())
    except (OSError, ValueError, UnicodeDecodeError):
        return None


def record_owner(tree, root):
    """Write ROOT's path and its directory's device into TREE."""
    path = Path(root).resolve()
    (tree / OWNER).write_bytes(str(path).encode())
    (tree / DEVICE).write_text(str(os.stat(path.parent).st_dev))


def orphan(tree):
    """Whether TREE, a clippy tree, outlived its checkout: it is a real
    directory named for the checkout it records, that checkout is gone, and
    the directory that held it is still there on the device it was on (a
    removed worktree; an unmounted disk leaves its mount point on another
    device, or no directory at all).  A tree without its owner files (made
    before trees named their checkout) is left to the idle sweep."""
    recorded = owner(tree)
    if recorded is None or tree.is_symlink() or not tree.is_dir():
        return False
    path, device = recorded
    parent = Path(path).parent
    return (tree == clippy_tree(tree.parent, path) and not Path(path).exists()
            and parent.is_dir() and os.stat(parent).st_dev == device)


def tree_lock(base, tree_name):
    """An open lock file for the clippy tree TREE_NAME, beside it under BASE
    so removing the tree leaves the lock."""
    return open(Path(base) / f'{tree_name}.lock', 'a')


def prune(base):
    """Remove the clippy trees under BASE that outlived their checkout,
    each under its lock, rechecked once held; a tree in use is skipped."""
    removed = []
    for tree in sorted(Path(base).iterdir()):
        if not orphan(tree):
            continue
        with tree_lock(base, tree.name) as held:
            try:
                fcntl.flock(held, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError:
                continue
            if orphan(tree):
                shutil.rmtree(tree)
                removed.append(tree)
    return removed


def run_clippy(root):
    """Cargo's JSON message lines for the workspace's warnings.

    ROMACS_CLIPPY_TARGET_DIR, when set, is where clippy builds instead of a
    full dev-profile tree inside the worktree's own target: one subdirectory
    per checkout, named by its path. Cargo names a path crate's artifacts by
    its path inside the workspace, so two checkouts sharing one directory
    would compile against each other's sources."""
    env = dict(os.environ)
    if env.get('ROMACS_CLIPPY_TARGET_DIR'):
        tree = clippy_tree(env['ROMACS_CLIPPY_TARGET_DIR'], root)
        tree.parent.mkdir(parents=True, exist_ok=True)
        with tree_lock(tree.parent, tree.name) as held:
            fcntl.flock(held, fcntl.LOCK_EX)    # `prune` removes no tree in use
            tree.mkdir(exist_ok=True)
            record_owner(tree, root)
            env['CARGO_TARGET_DIR'] = str(tree)
            done = subprocess.run(CLIPPY, cwd=root, stdout=subprocess.PIPE, text=True, env=env)
    else:
        done = subprocess.run(CLIPPY, cwd=root, stdout=subprocess.PIPE, text=True, env=env)
    if done.returncode:
        raise ValueError(f'`{" ".join(CLIPPY)}` failed with {done.returncode}; a failed build counts nothing')
    return done.stdout.splitlines()


def tracked(root):
    """The paths git has, or would have, in ROOT that exist."""
    listed = subprocess.run(['git', 'ls-files', '--cached', '--others', '--exclude-standard', '-z'],
                            cwd=root, check=True, stdout=subprocess.PIPE).stdout.decode()
    return [name for name in listed.split('\0') if name and (Path(root) / name).exists()]


def layout(root, strays):
    """{'root': [top-level entries], 'members_outside_crates': [...],
    'generated': [undeclared ...], 'legacy_primitives': N, 'primitives_outside_prims': N}."""
    names = tracked(root)
    members = tomllib.loads((Path(root) / 'Cargo.toml').read_text())['workspace']['members']
    primitives = primitive_index.vm2_primitives(Path(root).resolve() / 'crates/romacs-vm/src').values()
    return {'root': sorted({name.split('/', 1)[0] for name in names}),
            'members_outside_crates': sorted(m for m in members if not m.startswith('crates/')),
            'legacy_primitives': sum('variant' in p for p in primitives),
            'primitives_outside_prims': sum(strays.values()),
            'vm_replacements': sum(len(vm_replacements((Path(root) / n).read_text())) for n in names
                                   if ENGINE.fullmatch(n) and not TEST_FILE.search(n)),
            'generated': sorted(n for n in names if says_generated(root, n))}


def head(root, name):
    """NAME's first five lines."""
    with open(Path(root) / name, 'rb') as f:
        return f.read(2048).decode('utf-8', 'replace').split('\n')[:5]


@functools.cache
def kept_generated(root):
    """The generated files lisp/ keeps (lisp/GENERATED, and the loaddefs files tools/lisp-loaddefs
    makes), whose generated headers are expected."""
    listing = Path(root) / GENERATED_LIST
    if not listing.is_file():
        return frozenset()
    listed = {line.strip() for line in listing.read_text().splitlines() if line.strip() and not line.startswith('#')}
    return frozenset(listed | {str(p.relative_to(root)) for p in (Path(root) / 'lisp').rglob('*loaddefs.el')})


def says_generated(root, name):
    """Whether NAME, outside the generated files lisp/ keeps, GNU's test tree and upstream's under
    crates/vendor/, and no lockfile, says in its first lines that a tool writes it, and does not
    declare it."""
    if name.startswith((*GNU_TREES, unsafe_census.VENDOR)) or name in kept_generated(str(root)) \
            or Path(name).name == LOCKFILE or (Path(root) / name).is_symlink():
        return False
    try:
        lines = head(root, name)
    except FileNotFoundError:
        return False                                 # gone since it was listed (another run's scratch): none
    return any(GENERATED.search(line) for line in lines) and not smell_marks('\n'.join(lines), 'generated')


def measure(root, clippy_json=None):
    """Everything check and report read of the tree at ROOT."""
    crates, _, strays = crate_census(root)
    lines = Path(clippy_json).read_text().splitlines() if clippy_json else run_clippy(root)
    by_crate = lint_census(root, lines)
    functions, unread = lisp_functions.tree_census(root)
    over_files = long_files.tree_census(root)
    long = sorted(((count, path) for path, count in over_files.items()), reverse=True)
    return {'crates': crates, 'unsafe': unsafe_census.census(root), 'long': long, 'long_files': over_files,
            'strays': strays, 'lints_by_crate': by_crate, 'lints': sum(by_crate.values(), Counter()),
            'layout': layout(root, strays), 'functions': functions, 'unread': unread,
            'rust': rust_functions.tree_census(root)}


def summary(now):
    """What the ratchet compares of NOW, a measure: {'totals': {what: n}, 'generated': [...],
    'long_files': {path: lines}, 'long_functions': {function: code lines}}."""
    crates = sum(now['crates'].values(), Counter())
    unsafe = sum(now['unsafe'].values(), Counter())
    totals = {smell: crates[smell] for smell in TOTAL_CRATE_SMELLS}
    totals.update(unsafe_sites=unsafe['sites'] - unsafe['declared'], unsafe_undocumented=unsafe['undocumented'])
    totals.update({key: now['layout'][key] for key in ('legacy_primitives', 'primitives_outside_prims', 'vm_replacements')})
    totals.update({f'lint {lint}': n for lint, n in now['lints'].items()})
    return {'totals': totals, 'generated': list(now['layout']['generated']),
            'long_files': dict(now.get('long_files', {})),
            'long_functions': lisp_functions.long_functions(now['functions']),
            'lisp_keys': sorted(now['functions']), 'rust': rust_functions.summary(now['rust'])}


def declare(what):
    """How a new instance of WHAT is declared, or what to do instead."""
    kind, _, lint = what.partition(' ')
    return DECLARE[kind].format(lint) if lint else DECLARE[what]


def rises(base, tree):
    """Why TREE adds a smell to BASE, one line each: both are summaries."""
    had, have = base['totals'], tree['totals']
    found = [f'{what}: {have[what]}, above the {had.get(what, 0)} of its merge-base; '
             f'remove {have[what] - had.get(what, 0)}, or {declare(what)}'
             for what in sorted(have) if have[what] > had.get(what, 0)]
    return found + [f'generated: {name} is new; declare it with `SMELL(generated): reason` in its first lines'
                    for name in sorted(set(tree['generated']) - set(base['generated']))] \
        + long_files.rises(base.get('long_files', {}), tree.get('long_files', {})) \
        + lisp_functions.rises(base.get('long_functions', {}), tree['long_functions'],
                               base.get('lisp_keys'), tree.get('lisp_keys')) \
        + rust_functions.rises(base['rust'], tree['rust'])


def named(text):
    """The names the Top level section of ARCHITECTURE.md's TEXT gives in
    backquotes, a directory's trailing slash dropped."""
    section = re.search(r'^## Top level\n(.*?)(?=^## |\Z)', text, re.M | re.S)
    return {name.rstrip('/') for name in re.findall(r'`([^`\n]+)`', section[1] if section else '')}


def rules(root, now):
    """Why the tree at ROOT, measured as NOW, breaks a layout rule, one line each."""
    names = named((Path(root) / ARCHITECTURE).read_text())
    found = [f'top level: {entry} is not named in the Top level section of {ARCHITECTURE}; name it there'
             for entry in now['layout']['root'] if entry not in names]
    return found + [f'workspace member {member} is outside crates/; move it there'
                    for member in now['layout']['members_outside_crates']]


def unread(errors):
    """The findings for the own Lisp files tools/lib/lisp_functions.py cannot read."""
    return [f'{error}; fix: balance the file, or teach tools/lib/lisp_functions.py its syntax' for error in errors]


def rust_base(root, commit):
    """COMMIT's Rust functions summary (rust_functions.summary), measured from
    git's objects once and kept."""
    how = hashlib.sha256(b''.join((Path(__file__).resolve().parent / name).read_bytes()
                                  for name in RUST_COUNTING)).hexdigest()
    path = kept(f"rust {git(root, 'rev-parse', f'{commit}^{{tree}}')}", how)
    try:
        return json.loads(path.read_text())
    except (OSError, ValueError):
        pass
    counts = rust_functions.summary(rust_functions.commit_census(root, commit))
    try:
        keep(path, counts)
    except OSError:
        pass   # measured again next time
    return counts


def long_files_base(root, commit):
    """COMMIT's long-file map ({path: lines}), measured from git's objects once and kept."""
    how = hashlib.sha256(b''.join((Path(__file__).resolve().parent / name).read_bytes()
                                  for name in RUST_COUNTING)).hexdigest()
    path = kept(f"long_files {git(root, 'rev-parse', f'{commit}^{{tree}}')}", how)
    try:
        return json.loads(path.read_text())
    except (OSError, ValueError):
        pass
    counts = long_files.commit_census(root, commit)
    try:
        keep(path, counts)
    except OSError:
        pass   # measured again next time
    return counts


def functions_held_to_base(root, rev):
    """The long-file, long-function and floor findings, Lisp and Rust, for the tree
    at ROOT against its merge-base with REV, that merge-base read from git's objects."""
    commit = merge_base(root, rev)
    found, errors = lisp_functions.tree_census(root)
    base, _ = lisp_functions.commit_census(root, commit)
    return unread(errors) \
        + long_files.rises(long_files_base(root, commit), long_files.tree_census(root)) \
        + lisp_functions.rises(lisp_functions.long_functions(base),
                               lisp_functions.long_functions(found), base, found) \
        + rust_functions.rises(rust_base(root, commit), rust_functions.summary(rust_functions.tree_census(root)))


def git(root, *args):
    """A git command's output in ROOT, or None when it fails."""
    done = subprocess.run(['git', *args], cwd=root, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True)
    return None if done.returncode else done.stdout.strip()


def cache_dir():
    home = os.environ.get('XDG_CACHE_HOME') or Path.home() / '.cache'
    return Path(os.environ.get('ROMACS_SMELLS_CACHE') or Path(home) / 'romacs/smells')


def cargo_settings():
    """What Cargo and rustc take from outside the tree that can change which
    warnings a build has: their environment, and the configuration in Cargo's
    home. Where a build goes and how wide it runs change no warning."""
    apart = ('CARGO_HOME', 'CARGO_TARGET_DIR', 'CARGO_BUILD_TARGET_DIR', 'CARGO_BUILD_JOBS', 'CARGO_INCREMENTAL',
             'CARGO_TERM_COLOR')
    env = sorted((k, v) for k, v in os.environ.items()
                 if k.startswith(('CARGO_', 'RUSTFLAGS', 'RUSTC', 'CLIPPY_')) and k not in apart)
    home = Path(os.environ.get('CARGO_HOME') or Path.home() / '.cargo')
    return env, [(name, (home / name).read_text()) for name in ('config', 'config.toml') if (home / name).is_file()]


def counting():
    """What a tree's counts depend on beside the tree: this code, Clippy, and
    Cargo's settings from outside the tree."""
    code = b''.join((Path(__file__).resolve().parent / name).read_bytes() for name in COUNTING)
    clippy = subprocess.run(['cargo', 'clippy', '-V'], stdout=subprocess.PIPE, check=True).stdout
    return hashlib.sha256(code + clippy + repr(cargo_settings()).encode()).hexdigest()


def kept(tree, how):
    """Where TREE's counts are kept, counted HOW."""
    return cache_dir() / f'{hashlib.sha256(f"{tree} {how}".encode()).hexdigest()}.json'


def keep(path, counts):
    path.parent.mkdir(parents=True, exist_ok=True)
    scratch = path.with_suffix(f'.{os.getpid()}')
    scratch.write_text(json.dumps(counts))
    os.replace(scratch, path)


def clean_tree(root):
    """The tree ROOT's files are, when git has all of them, else None: the
    index's tree, with nothing unstaged and nothing untracked."""
    if git(root, 'diff', '--quiet') is None or git(root, 'ls-files', '--others', '--exclude-standard') != '':
        return None
    return git(root, 'write-tree')


def base_counts(root, commit, how):
    """COMMIT's summary, measured once: in the one kept checkout, one measurer at a time."""
    path = kept(git(root, 'rev-parse', f'{commit}^{{tree}}'), how)
    if path.exists():
        return json.loads(path.read_text())
    cache = cache_dir()
    cache.mkdir(parents=True, exist_ok=True)
    with open(cache / 'lock', 'w') as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        if not path.exists():
            print(f'smells: measuring the merge-base {commit[:12]}, once', file=sys.stderr)
            checkout = cache / 'base'
            moved = git(checkout, 'checkout', '--detach', '--force', commit) if (checkout / '.git').exists() \
                else git(root, 'worktree', 'add', '--detach', '--force', str(checkout), commit)
            if moved is None or git(checkout, 'clean', '-fdq') is None:
                raise ValueError(f'cannot check the merge-base {commit[:12]} out into {checkout}')
            keep(path, summary(measure(checkout)))
    return json.loads(path.read_text())


def trunk_ref(root, rev):
    """REV, or origin/REV in a clone that has only the remote-tracking trunk."""
    remote = f'origin/{rev}'
    if git(root, 'rev-parse', '--verify', '--quiet', rev) is None and git(root, 'rev-parse', '--verify', '--quiet', remote):
        return remote
    return rev


def merge_base(root, rev):
    """The commit of the trunk REV that HEAD is held to. Where a branch and the
    trunk have merged each other there are several merge-bases; the one on the
    trunk's own line (its first parents) is the trunk the branch last took in,
    and what the branch has beyond it is the branch's own."""
    rev = trunk_ref(root, rev)
    bases = (git(root, 'merge-base', '--all', 'HEAD', rev) or '').split()
    if len(bases) > 1:
        trunk = set(git(root, 'rev-list', '--first-parent', rev).split())
        bases = [b for b in bases if b in trunk]
    if len(bases) != 1:
        raise ValueError(f'no single merge-base with {rev}; name the trunk with --base or ROMACS_BASE'
                         + (', or merge it into the branch' if bases else ''))
    return bases[0]


def held_to_base(root, rev, tree, keep_own=True):
    """`rises` for the tree at ROOT, whose summary is TREE, against its merge-base
    with REV. TREE is kept first when git has the whole tree (and KEEP_OWN: it
    was measured here, not from supplied diagnostics), so a tree that is its own
    merge-base, or a later branch's, is not measured twice."""
    commit = merge_base(root, rev)
    how = counting()
    own = keep_own and clean_tree(root)
    if own:
        keep(kept(own, how), tree)
    return rises(base_counts(root, commit, how), tree)


def report(now, top=12):
    unsafe = unsafe_census.report(now['unsafe'])
    crates = [f'{"crate":32} {"allows":>7} {"todos":>6} {"long":>5}']
    total = Counter()
    for crate, tally in sorted(now['crates'].items(), key=lambda item: -sum(item[1].values())):
        if any(tally[s] for s in CRATE_SMELLS):
            total.update(tally)
            crates.append(f'{crate:32} {tally["allows"]:>7} {tally["todos"]:>6} {tally["long_files"]:>5}')
    crates.append(f'{"total":32} {total["allows"]:>7} {total["todos"]:>6} {total["long_files"]:>5}')
    long = [f'{lines:>7} {path}' for lines, path in now['long'][:top]]
    lints = [f'{n:>7} {lint}' for lint, n in sorted(now['lints'].items(), key=lambda item: (-item[1], item[0]))]
    per_crate = [f'{sum(c.values()):>7} {crate}' for crate, c in
                 sorted(now['lints_by_crate'].items(), key=lambda item: -sum(item[1].values()))]
    lay = now['layout']
    over = lisp_functions.long_functions(now['functions'])
    functions = [f'{code:>7} {name}  {place}' for code, place, name in
                 sorted(over.values(), key=lambda row: (-row[0], row[1]))[:top]]
    return '\n'.join(['unsafe (tools/lib/unsafe_census.py):', unsafe, '', 'smells (undeclared):', *crates, '',
                      f'longest undeclared files ({len(now["long"])} over {LONG_FILE_LINES} lines):', *long, '',
                      f'warnings by lint ({sum(now["lints"].values())}):', *lints, '',
                      'warnings by crate:', *per_crate, '',
                      f'longest undeclared Lisp functions ({len(over)} over '
                      f'{lisp_functions.LONG_FUNCTION_LINES} code lines):', *functions, '',
                      f'layout: {len(lay["root"])} top-level entries, {lay["legacy_primitives"]} primitives '
                      f'registered in lib.rs, {lay["primitives_outside_prims"]} undeclared outside {PRIMS}, '
                      f'{len(lay["generated"])} undeclared generated files tracked',
                      *(f'{n:>7} {path}' for path, n in sorted(now['strays'].items()))])


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('command', choices=['check', 'check-functions', 'report', 'prune'])
    parser.add_argument('--root', default='.')
    parser.add_argument('--clippy-json', help="cargo clippy's JSON messages, instead of running it")
    parser.add_argument('--base', default=os.environ.get('ROMACS_BASE') or 'beta',
                        help='check: the trunk whose merge-base the tree is held to')
    args = parser.parse_args()
    if args.command == 'prune':
        base = os.environ.get('ROMACS_CLIPPY_TARGET_DIR')
        for tree in prune(base) if base and Path(base).is_dir() else []:
            print(f'smells: removed {tree}, whose checkout is gone')
        return 0
    try:
        if args.command == 'check-functions':
            found = functions_held_to_base(args.root, args.base)
        else:
            now = measure(args.root, args.clippy_json)
            if args.command == 'report':
                print(report(now))
                return 0
            found = rules(args.root, now) + unread(now['unread']) + held_to_base(args.root, args.base, summary(now),
                                                         keep_own=not args.clippy_json)
    except (ValueError, subprocess.CalledProcessError) as exc:
        print(f'smells: {exc}', file=sys.stderr)
        return 1
    for problem in found:
        print(f'smells: {problem}', file=sys.stderr)
    return 1 if found else 0


if __name__ == '__main__':
    sys.exit(main())
