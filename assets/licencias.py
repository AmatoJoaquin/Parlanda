"""Junta en LICENCIAS.txt los avisos de todo lo que va dentro del .exe. Repetir al cambiar Cargo.lock.

python assets/licencias.py
"""
import html
import json
import re
import subprocess
from collections import defaultdict
from pathlib import Path

ROOT = Path(__file__).parent.parent
NOTICE = re.compile(r"(licen[sc]e|copying|copyright|notice|unlicense|ofl|ufl)", re.I)
META = ["cargo", "metadata", "--format-version", "1", "--locked", "--filter-platform", "x86_64-pc-windows-msvc"]


def shipped(meta):
    """Lo que se enlaza en la app: ni las pruebas ni lo que solo sirve para compilar."""
    nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
    seen, pending = set(), [meta["resolve"]["root"]]
    while pending:
        here = pending.pop()
        if here not in seen:
            seen.add(here)
            pending += [d["pkg"] for d in nodes[here]["deps"] if any(k["kind"] is None for k in d["dep_kinds"])]
    seen.remove(meta["resolve"]["root"])
    return sorted((p for p in meta["packages"] if p["id"] in seen), key=lambda p: (p["name"], p["version"]))


def notices(folder):
    for file in sorted(folder.rglob("*")):
        inside = file.relative_to(folder).parts
        # Las fuentes de egui traen algunos avisos con el nombre de la fuente.
        named = NOTICE.match(file.name) or (inside[0] == "fonts" and file.suffix == ".txt")
        if file.is_file() and named and file.suffix not in (".rs", ".h", ".c") and inside[0] != "tests":
            yield file.read_text(encoding="utf-8", errors="replace")


def main():
    packages = shipped(json.loads(subprocess.check_output(META, cwd=ROOT, encoding="utf-8")))
    users, texts = defaultdict(list), {}

    def add(who, text):
        key = " ".join(text.split()).lower()
        texts.setdefault(key, text.replace("\r\n", "\n").strip("\n"))
        if who not in users[key]:
            users[key].append(who)

    sysroot = Path(subprocess.check_output(["rustc", "--print", "sysroot"], encoding="utf-8").strip())
    docs = sysroot / "share" / "doc" / "rust"
    apache = (docs / "licenses" / "Apache-2.0.txt").read_text(encoding="utf-8")
    bare = []
    for package in packages:
        who, terms = f'{package["name"]} {package["version"]}', package["license"] or ""
        own = list(notices(Path(package["manifest_path"]).parent))
        for text in own:
            add(who, text)
        at_root = any(NOTICE.match(f.name) for f in Path(package["manifest_path"]).parent.iterdir())
        if at_root:
            continue
        # El autor no incluyó el archivo: se toma la licencia de las que ofrece que no pide otro aviso.
        sibling = next((p for p in packages if package["repository"] and p["repository"] == package["repository"]
                        and p["license"] == terms and any(NOTICE.match(f.name) for f in Path(p["manifest_path"]).parent.iterdir())), None)
        if sibling:
            for text in notices(Path(sibling["manifest_path"]).parent):
                add(who, text)
        elif "Apache-2.0" in terms:
            add(who, apache)
        elif terms == "BSL-1.0":
            boost = next(p for p in packages if p["name"] == "error-code")  # Del mismo autor.
            add(who, next(notices(Path(boost["manifest_path"]).parent)))
        else:
            bare.append(f"{who} ({terms}, {package['repository']})")
    library = (docs / "COPYRIGHT-library.html").read_text(encoding="utf-8")
    plain = lambda page: html.unescape(re.sub(r"<[^>]+>", "", page))
    # Cada texto aparece una vez por librería; aquí, una sola con la lista de quienes lo usan.
    for crate in re.split(r"<h3>", library)[1:]:
        name = plain(crate.split("</h3>")[0]).strip("\U0001F4E6 ")
        for text in re.findall(r"<pre>(.*?)</pre>", crate, re.S):
            add(f"{name} (biblioteca de Rust)", plain(text))
    library = plain(re.sub(r"<details>.*?</details>", "", library, flags=re.S))
    add("Biblioteca estándar de Rust", re.sub(r"\n\s*\n+", "\n\n", library))

    line = "=" * 78
    out = ["Parlanda", "", "Parlanda es software libre, con licencia GPL-3.0. No tiene ninguna garantía.",
           "También incluye el trabajo de otras personas. Esto es lo que usa, con sus licencias.", "",
           *(f'{p["name"]} {p["version"]}: {p["license"]}' for p in packages)]
    out += ["", line, "Parlanda", line, "", (ROOT / "LICENSE").read_text(encoding="utf-8").strip("\n")]
    for key in sorted(texts, key=lambda k: users[k][0].lower()):
        out += ["", line, ", ".join(users[key]), line, "", texts[key]]
    (ROOT / "LICENCIAS.txt").write_text("\n".join(out) + "\n", encoding="utf-8", newline="\n")
    print(len(packages), "librerías,", len(texts), "textos; sin texto:", bare or "ninguna")


main()
