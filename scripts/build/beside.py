# Looks at what a package is to have that is not AliDesk's and is in files of its own, and ends with an error that says
# what it is if AliDesk could not be given out with it: a program or a library that is not in packaging/licences.txt, one
# with none of the texts that go with it, an FFmpeg that is not under the LGPL, or a program that would load another
# FFmpeg. scripts/build/packages.sh runs it:
#
#   beside.py packaging/licences.txt FOLDER     FOLDER is as the / of who installs that package
import configparser
import os
import re
import subprocess
import sys

LIST, ROOT = sys.argv[1:]
BESIDE = 'usr/lib/alidesk'
OURS = ['usr/bin/alidesk', f'{BESIDE}/alidesk-session']
LICENCES = 'usr/share/doc/alidesk/licences'
INSIDE_OURS = ['alidesk.txt', 'rust/crates.txt', 'rust/standard-library.html']
LGPL = 'LGPL version 2.1 or later'

read = configparser.ConfigParser(delimiters='=', comment_prefixes=';', interpolation=None)
read.optionxform = str
with open(LIST, encoding='utf-8') as file:
    read.read_file(file)
listed = {name: said.split() for name, said in read['beside'].items()}

there = []
for folder, _, names in os.walk(ROOT):
    for name in names:
        path = os.path.join(folder, name)
        if os.path.islink(path):
            continue
        with open(path, 'rb') as file:
            if file.read(4) == b'\x7fELF':
                there.append(os.path.relpath(path, ROOT))

for path in sorted(there):
    folder, name = os.path.split(path)
    if path not in OURS and (folder != BESIDE or name not in listed):
        sys.exit(f"{path} is in the package, and {LIST} does not say under which licence")
    for text in INSIDE_OURS if path in OURS else listed[name][1:]:
        text = os.path.join(LICENCES, text)
        if not os.path.isfile(os.path.join(ROOT, text)) or not os.path.getsize(os.path.join(ROOT, text)):
            sys.exit(f"{path} is to go with {text}, which is not in the package")

    # Whoever looks for one of these is to find the one that is here, and not one of the system with the same name, which
    # is under the GPL
    said = subprocess.run(['readelf', '--dynamic', '--wide', os.path.join(ROOT, path)], check=True, text=True,
                          capture_output=True).stdout
    takes = [library for library in re.findall(r'\(NEEDED\).*\[(.*)\]', said) if library in listed]
    looks = re.findall(r'\((?:RUNPATH|RPATH)\).*\[(.*)\]', said)
    if takes and looks != ['$ORIGIN']:
        sys.exit(f"{path} would look for {' and '.join(takes)} in {':'.join(looks) or 'the folders of the system'}")
    for library in takes:
        if f'{BESIDE}/{library}' not in there:
            sys.exit(f"{path} takes {library}, which is not in the package")

for path in OURS:
    if path not in there:
        sys.exit(f"{path} is not in the package")

# What FFmpeg says of itself, which is what it was built with. It is read in the file, where it is what the function
# that says it (avcodec_license, avutil_license) answers with: a library for another kind of machine is not run here
for name in listed:
    of = re.match(r'lib(av[a-z]+)\.so\.', name)
    if of and f'{BESIDE}/{name}' in there:
        with open(os.path.join(ROOT, BESIDE, name), 'rb') as file:
            says = re.findall(rb'lib%s license: ([^\0]*)\0' % of[1].encode(), file.read())
        if says != [LGPL.encode()]:
            sys.exit(f"{name} says that it is under {b' and '.join(says).decode(errors='replace') or 'nothing'}, and "
                     f"not {LGPL}")
