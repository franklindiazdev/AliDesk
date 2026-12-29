# Says the crates of others that are in the programs and in the page, each with the licence it is taken under, and then
# the texts of them all, as each one brings them: it is the crates.txt of a package. scripts/build/stage.sh runs it, from
# the folder of AliDesk:
#
#   crates.py packaging/licences.txt scripts/build/licences scripts/build/notices.txt
#
# The first has the licences there may be: a crate that can be taken under none of them ends this with an error. In the
# second there are the texts that a crate should bring and does not, each in a file with its name (NAME.txt). The third
# says which notices of others are only inside of the code of a crate
import configparser
import hashlib
import html
import json
import os
import re
import subprocess
import sys
import textwrap

LICENCES, KEPT, NOTICES = sys.argv[1:]
IS_LICENCE = re.compile(r'licen[cs]e|copying|copyright|notice|^(ofl|ufl)\b', re.I)
NO_TEXT = ('.rs', '.py', '.js', '.html', '.orig')
IS_FONT = re.compile(r'\.(ttf|otf|ttc|woff2?|pcf|bdf)$', re.I)
# The one licence whose text is the same for all, with nobody's name in it. So who brings none has that of the others.
# The rest are to be given with the notice of who wrote it, which nobody else has
FOR_ALL, IS_FOR_ALL = 'Apache-2.0', '[name of copyright owner]'


# The packages that `roots` have in them on that system, but the ones that are only there to build them or to test them
def shipped(target, roots):
    asked = ['cargo', 'metadata', '--locked', '--offline', '--format-version', '1', '--filter-platform', target]
    said = json.loads(subprocess.run(asked, check=True, stdout=subprocess.PIPE).stdout)
    packages = {package['id']: package for package in said['packages']}
    needs = {node['id']: node['deps'] for node in said['resolve']['nodes']}
    left = [id for id, package in packages.items() if package['name'] in roots]
    found = set()
    while left:
        id = left.pop()
        if id not in found:
            found.add(id)
            left += [dep['pkg'] for dep in needs[id] if any(kind['kind'] is None for kind in dep['dep_kinds'])]
    # (what has no source is AliDesk's own)
    return {id: packages[id] for id in found if packages[id]['source']}


def read(path):
    with open(path, encoding='utf-8', errors='replace') as file:
        return file.read().strip()


# The ways a crate may be taken: each has the licences that go with it at once. It is as SPDX says it, as in
# `(MIT OR Apache-2.0) AND Unicode-3.0`, or the old way, with a / for an OR
def ways(licence):
    words = re.findall(r'[()/]|[^\s()/]+', licence)

    def either():
        found = both()
        while words and words[0] in ('OR', '/'):
            words.pop(0)
            found += both()
        return found

    def both():
        found = one()
        while words and words[0] == 'AND':
            words.pop(0)
            found = [first | second for second in one() for first in found]
        return found

    def one():
        name = words.pop(0)
        if name == '(':
            found = either()
            words.pop(0)
            return found
        if words and words[0] == 'WITH':
            name = f'{name} WITH {words[1]}'
            del words[:2]
        return [{name}]

    return either()


# The files of that folder that say a licence, wherever they are in it, by their path in it. The one of a font is a text
# beside it, whatever its name is, and a protocol of Wayland says it in itself
def licences_in(folder):
    for at, folders, files in os.walk(folder):
        folders[:] = sorted(set(folders) - {'target', 'tests'})
        with_fonts = any(IS_FONT.search(name) for name in files)
        for name in sorted(files):
            path = os.path.join(at, name)
            if IS_LICENCE.search(name) and not name.endswith(NO_TEXT) or with_fonts and name.endswith('.txt'):
                yield os.path.relpath(path, folder), read(path)
            elif name.endswith('.xml'):
                for said in re.findall('<copyright>(.*?)</copyright>', read(path), re.S):
                    said = html.unescape(re.sub(r'^\s*<!\[CDATA\[|\]\]>\s*$', '', said))
                    yield os.path.relpath(path, folder), textwrap.dedent(said.strip('\n')).strip()


# The notices of others that are inside of the code of a crate, by its name: the file, which lines, and what they are to
# be, by the beginning of their sum
def notices():
    found = {}
    for line in read(NOTICES).split('\n'):
        if line and not line.startswith('#'):
            crate, file, lines, expected = line.split()[:4]
            found.setdefault(crate, []).append((file, lines, expected))
    return found


def notice(named, folder, file, lines, expected):
    first, last = map(int, lines.split('-'))
    path = os.path.join(folder, file)
    said = b''
    if os.path.exists(path):
        with open(path, 'rb') as code:
            said = b''.join(code.readlines()[first - 1:last])
    now = hashlib.sha256(said).hexdigest()[:len(expected)]
    if now != expected:
        sys.exit(f'{named} does not have in the lines {lines} of its {file} the notice that {NOTICES} says: see where '
                 f'it is now, and put it there. (The sum of what those lines have is {now})')
    return f'{file}, lines {lines}', textwrap.dedent(said.decode()).strip()


list_of = configparser.ConfigParser(delimiters=['='], comment_prefixes=[';'], interpolation=None)
list_of.optionxform = str
with open(LICENCES, encoding='utf-8') as file:
    list_of.read_file(file)


# A text with nothing of how it was cut in lines, nor of the code it is a comment of
def in_a_line(text):
    return re.sub(r'[\s*/#]+', ' ', text).lower()


words_of = {licence: in_a_line(words) for licence, words in list_of['inside'].items()}
order = list(words_of)


def is_text_of(licence, text):
    return words_of[licence] in in_a_line(text)


# The licences a crate is taken under, and whether it lacks the text for all. `found` are the texts it brings
def taken_under(named, licence, found):
    if not licence:
        sys.exit(f'{named} does not say which its licence is')
    may_be = ways(licence)
    allowed = sorted((way for way in may_be if way <= set(order)), key=lambda way: sorted(map(order.index, way)))
    if not allowed:
        sys.exit(f'{named} is under {licence}, which {LICENCES} does not have')
    # (a text that is further in is of something in the crate, and says nothing of what is chosen for the rest of it)
    always = set.intersection(*may_be)
    brought = {one for one in order for name, text in found
               if is_text_of(one, text) and ('/' not in name or one in always)}
    for lacks in (set(), {FOR_ALL}):
        for way in allowed:
            if way - brought <= lacks:
                return ' and '.join(sorted(way, key=order.index)), bool(lacks)
    sys.exit(f"{named} is under {licence} and does not bring its text, which is to go with it: find it, and leave it in "
             f"{os.path.join(KEPT, named.split()[0])}.txt")


# The programs are for the system that Cargo is told to build for, as it is in the image that builds for another kind of
# machine, or for the one of the Rust that builds them (x86_64-unknown-linux-gnu, or aarch64-). Each has some crates
# that the other has not
system = os.environ.get('CARGO_BUILD_TARGET') or re.search(
    '^host: (.+)$', subprocess.run(['rustc', '-vV'], check=True, text=True, stdout=subprocess.PIPE).stdout, re.M)[1]
crates = shipped(system, ['alidesk_session', 'alidesk_service'])
crates.update(shipped('wasm32-unknown-unknown', ['alidesk_viewer']))
crates = sorted(crates.values(), key=lambda crate: (crate['name'], crate['version']))

inside = notices()
if gone := set(inside) - {crate['name'] for crate in crates}:
    sys.exit(f"There is nothing of {', '.join(sorted(gone))} in AliDesk any more: {NOTICES} is not to have it")

# Each text once, with all that bring it
texts = {}
with_none = []
print("""The crates of others that are in alidesk, in alidesk-session and in the page, with the licence each says it has and
the one it is taken under here, and then the texts of them, with the notices of others that some have in their code.
""")
for crate in crates:
    named = f"{crate['name']} {crate['version']}"
    folder = os.path.dirname(crate['manifest_path'])
    found = list(licences_in(folder))
    kept = os.path.join(KEPT, f"{crate['name']}.txt")
    if os.path.exists(kept):
        found.append(('which it does not bring', read(kept)))
    under, lacks_text = taken_under(named, crate['license'], found)
    by = f", by {', '.join(crate['authors'])}" if crate['authors'] else ''
    print(f"{named}: {crate['license']}. Taken under {under}{by}. {crate['repository'] or ''}".rstrip())
    if lacks_text:
        with_none.append(f'{named} (which brings none{by})')
    for file, lines, expected in inside.get(crate['name'], []):
        found.append(notice(named, folder, file, lines, expected))
    for name, text in found:
        texts.setdefault(text, []).append(f'{named} ({name})')

for_all = next((text for text in texts if is_text_of(FOR_ALL, text) and IS_FOR_ALL in text), None)
if with_none and not for_all:
    sys.exit(f"No crate brings the text of {FOR_ALL}, which {', '.join(with_none)} is to go with")
for text, brought_by in texts.items():
    brought_by += with_none if text == for_all else []
    print(f"\n{'=' * 80}\n{', '.join(brought_by)}\n{'=' * 80}\n\n{text}")
