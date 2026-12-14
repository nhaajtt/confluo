"""Lists up to <cap> files per extension under the given folders, one path per line, for scripts/kind-eval.sh.
usage: python -I scripts/kind-list.py <cap> <folder>..."""
import os, sys

cap = int(sys.argv[1])
seen = {}
for root in sys.argv[2:]:
    stack = [root]
    while stack:
        d = stack.pop()
        try:
            it = list(os.scandir(d))
        except OSError:
            continue
        for e in sorted(it, key=lambda x: x.name):
            try:
                if e.is_dir(follow_symlinks=False):
                    stack.append(e.path)
                elif e.is_file(follow_symlinks=False) and e.stat().st_size < 64 << 20:
                    ext = e.name.rsplit(".", 1)[1].lower() if "." in e.name else ""
                    seen[ext] = seen.get(ext, 0) + 1
                    if seen[ext] <= cap:
                        print(e.path.replace("\\", "/"))
            except OSError:
                pass
