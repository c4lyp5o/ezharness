#!/usr/bin/env python3
"""Read a PDF, Word, Excel or PowerPoint file. JSON comes in on stdin; what's
printed goes to the agent. Ghostscript reads PDFs, and Tesseract scans."""
import csv
import datetime
import io
import json
import os
import posixpath
import re
import shutil
import subprocess
import sys
import tempfile
import xml.etree.ElementTree as ET
import zipfile

MOST_TEXT = 2_500_000
MOST_XML = 100 << 20
MOST_PAGES = 300
SCANNED_PAGES = 10


def fail(why):
    print(why)
    sys.exit(1)


def local(e):
    return e.tag.rpartition("}")[2] if isinstance(e.tag, str) else ""


def attr(e, name):
    """An attribute with a namespace. A slide has an `id` and an `r:id`."""
    return next((v for k, v in e.attrib.items() if k.endswith("}" + name)), None)


# ── PDF ──

def run(command, seconds):
    return subprocess.run(command, capture_output=True, text=True, errors="replace", timeout=seconds)


def pdf(path, pages):
    if not shutil.which("gs"):
        fail("Reading PDFs needs Ghostscript. Tell the user to install it: sudo apt install ghostscript")
    tmp = tempfile.mkdtemp()
    file = f"{tmp}/in.pdf"
    shutil.copyfile(path, file)
    gs = ["gs", "-q", "-dNOPAUSE", "-dSAFER"]
    count = run(gs + ["-dNODISPLAY", f"--permit-file-read={file}", "-c", f"({file}) (r) file runpdfbegin pdfpagecount = quit"], 30).stdout.split()
    if not count or not count[-1].isdigit() or count[-1] == "0":
        fail("This PDF can't be opened. It may be damaged, or need a password.")
    total = int(count[-1])
    first, last = 1, total
    if pages:
        m = re.fullmatch(r"\s*(\d+)\s*(?:-\s*(\d+)\s*)?", str(pages))
        if not m:
            fail("`pages` must be like 3 or 2-5")
        first, last = int(m[1]), min(int(m[2] or m[1]), total)
        if not 1 <= first <= last:
            fail(f"It has pages 1 to {total}.")
    end = min(last, first + MOST_PAGES - 1)
    run(gs + ["-dBATCH", "-sDEVICE=txtwrite", f"-dFirstPage={first}", f"-dLastPage={end}", f"-sOutputFile={tmp}/%d.txt", file], 100)
    text = {}
    for n in range(first, end + 1):
        try:
            with open(f"{tmp}/{n - first + 1}.txt", errors="replace") as f:
                text[n] = f.read().strip("\n").rstrip()
        except FileNotFoundError:
            text[n] = ""
    # Pages that are just a picture.
    scans = [n for n in text if len("".join(text[n].split())) < 20]
    todo = scans[:SCANNED_PAGES] if shutil.which("tesseract") else []
    if todo:
        run(gs + ["-dBATCH", "-sDEVICE=pnggray", "-r200", "-sPageList=" + ",".join(map(str, todo)), f"-sOutputFile={tmp}/%d.png", file], 60)
        language = os.environ.get("EZHARNESS_PLUGIN_DOCUMENTS__LANGUAGE", "eng")
        for i, n in enumerate(todo, 1):
            seen = run(["tesseract", f"{tmp}/{i}.png", "-", "-l", language], 60)
            if seen.returncode == 0 and len(seen.stdout.strip()) > len(text[n]):
                text[n] = "(read from a picture, so it may have mistakes)\n" + seen.stdout.strip()
    out = [f"PDF, {total} page{'s' if total > 1 else ''}"]
    out += [f"\n--- page {n} ---\n{text[n] or '(no text)'}" for n in text]
    if len(scans) > len(todo):
        why = f"Ask for more with `pages`, {SCANNED_PAGES} at a time." if todo else "To read them, tell the user to install Tesseract: sudo apt install tesseract-ocr"
        out.append(f"\n({len(scans) - len(todo)} more pages look like pictures. {why})")
    if end < last:
        out.append(f"\n(Stopped after page {end}. Ask for more with `pages`.)")
    return "\n".join(out)


# ── Office files: XML in a zip ──

class Office:
    def __init__(self, path):
        self.zip = zipfile.ZipFile(path)
        self.names = set(self.zip.namelist())

    def open(self, name):
        if self.zip.getinfo(name).file_size > MOST_XML:
            fail("It is too big to read.")
        return self.zip.open(name)

    def xml(self, name):
        with self.open(name) as f:
            return ET.parse(f).getroot()

    def links(self, name):
        """What a part refers to: id → (kind, part)."""
        folder, base = posixpath.split(name)
        rels = f"{folder}/_rels/{base}.rels"
        if rels not in self.names:
            return {}
        return {r.get("Id"): (r.get("Type", "").rpartition("/")[2], posixpath.normpath(posixpath.join("/" + folder, r.get("Target", ""))).lstrip("/"))
                for r in self.xml(rels)}


def words(e):
    """The text in a paragraph."""
    out = ""
    for c in e:
        kind = local(c)
        if kind == "t":
            out += c.text or ""
        elif kind == "tab":
            out += "\t"
        elif kind in ("br", "cr"):
            out += "\n"
        elif kind not in ("pPr", "rPr", "del", "moveFrom", "Fallback"):
            out += words(c) + ("\n" if kind == "p" else "")
    return out


def word(office):
    def blocks(e):
        for c in e:
            kind = local(c)
            if kind == "p":
                line = words(c).strip()
                style = next((attr(s, "val") or "" for s in c.iter() if local(s) == "pStyle"), "")
                if line and (m := re.fullmatch(r"Heading([1-6])", style)):
                    line = "#" * int(m[1]) + " " + line
                elif line and any(local(s) == "numPr" for s in c.iter()):
                    line = "- " + line
                yield line
            elif kind == "tbl":
                for row in (r for r in c.iter() if local(r) == "tr"):
                    yield " | ".join(" ".join(words(cell).split()) for cell in row if local(cell) == "tc")
                yield ""
            elif kind in ("body", "sdt", "sdtContent", "ins", "customXml"):
                yield from blocks(c)
    text = "\n".join(blocks(office.xml("word/document.xml")))
    return "Word document\n\n" + re.sub(r"\n{3,}", "\n\n", text).strip()


def excel(office, only):
    book = office.xml("xl/workbook.xml")
    links = office.links("xl/workbook.xml")
    epoch = datetime.datetime(1904, 1, 1) if any(local(e) == "workbookPr" and e.get("date1904") in ("1", "true") for e in book) else datetime.datetime(1899, 12, 30)
    shared = []
    if "xl/sharedStrings.xml" in office.names:
        for si in office.xml("xl/sharedStrings.xml"):
            shared.append("".join(t.text or "" for part in si if local(part) in ("t", "r") for t in ([part] if local(part) == "t" else part) if local(t) == "t"))
    # Which cell styles are dates.
    dates = set()
    if "xl/styles.xml" in office.names:
        styles = office.xml("xl/styles.xml")
        custom = {f.get("numFmtId"): f.get("formatCode", "") for f in styles.iter() if local(f) == "numFmt"}
        for xfs in (e for e in styles if local(e) == "cellXfs"):
            for i, xf in enumerate(xfs):
                number = xf.get("numFmtId", "0")
                code = re.sub(r'"[^"]*"|\[[^\]]*\]|\\.', "", custom.get(number, "")).lower()
                if int(number) in (*range(14, 23), 45, 46, 47) or re.search(r"[ydhs]", code) and "general" not in code:
                    dates.add(str(i))

    def value(cell):
        kind, raw = cell.get("t", "n"), next((v.text or "" for v in cell if local(v) == "v"), "")
        if not raw and (formula := next((f.text for f in cell if local(f) == "f" and f.text), None)):
            return f"={formula}"  # never worked out
        if kind == "inlineStr":
            return "".join(t.text or "" for t in cell.iter() if local(t) == "t")
        if kind == "s":
            return shared[int(raw)] if raw else ""
        if kind == "b":
            return "TRUE" if raw == "1" else "FALSE"
        if kind == "n" and raw and cell.get("s") in dates:
            try:
                at = epoch + datetime.timedelta(seconds=round(float(raw) * 86400))
            except (ValueError, OverflowError):
                return raw
            if float(raw) < 1:
                return f"{at:%H:%M:%S}"
            return f"{at:%Y-%m-%d}" if float(raw).is_integer() else f"{at:%Y-%m-%d %H:%M}"
        return raw

    def column(ref):
        n = 0
        for c in re.match(r"[A-Z]*", ref or "")[0]:
            n = n * 26 + ord(c) - 64
        return n - 1

    sheets = [(s.get("name"), links.get(attr(s, "id"), ("", ""))[1]) for s in book.iter() if local(s) == "sheet"]
    names = ", ".join(name for name, _ in sheets)
    if only is not None and only not in [name for name, _ in sheets]:
        fail(f"It has no sheet called {only!r}. Its sheets: {names}")
    out = io.StringIO()
    write = csv.writer(out, lineterminator="\n")
    out.write(f"Excel workbook. Sheets: {names}\n")
    for name, part in sheets:
        if only not in (None, name) or part not in office.names or "worksheets/" not in part:
            continue
        out.write(f"\n--- sheet {name} ---\n")
        with office.open(part) as f:
            for _, row in ET.iterparse(f):
                if local(row) != "row":
                    continue
                cells = []
                for c in (c for c in row if local(c) == "c"):
                    at = column(c.get("r"))
                    # As wide as Excel gets.
                    cells += [""] * (min(at, 16_384) - len(cells))
                    cells.append(value(c))
                if any(cells):
                    write.writerow(cells)
                row.clear()
                if out.tell() > MOST_TEXT:
                    return out.getvalue()
    return out.getvalue()


def powerpoint(office):
    links = office.links("ppt/presentation.xml")
    slides = [links[attr(s, "id")][1] for s in office.xml("ppt/presentation.xml").iter() if local(s) == "sldId" and attr(s, "id") in links]
    slides = slides or sorted(n for n in office.names if re.fullmatch(r"ppt/slides/slide\d+\.xml", n))

    def text(part):
        return [line for p in office.xml(part).iter() if local(p) == "p" and (line := words(p).strip())]
    out = [f"PowerPoint, {len(slides)} slide{'' if len(slides) == 1 else 's'}"]
    for n, part in enumerate(slides, 1):
        out += [f"\n--- slide {n} ---", *text(part)]
        for kind, notes in office.links(part).values():
            # Each also repeats the slide's number.
            if kind == "notesSlide" and (said := [t for t in text(notes) if t != str(n)]):
                out += ["Notes:", *said]
    return "\n".join(out)


def read(args):
    path = str(args["path"])
    try:
        with open(path, "rb") as f:
            head = f.read(1024)
    except OSError as e:
        fail(f"{path}: {e.strerror}")
    if b"%PDF-" in head:
        return pdf(path, args.get("pages"))
    if head.startswith(b"\xd0\xcf\x11\xe0"):
        fail("It's an old Office file (.doc, .xls or .ppt), or it has a password. Ask for it as .docx, .xlsx, .pptx or PDF, without a password.")
    if zipfile.is_zipfile(path):
        office = Office(path)
        if "word/document.xml" in office.names:
            return word(office)
        if "xl/workbook.xml" in office.names:
            return excel(office, args.get("sheet"))
        if "ppt/presentation.xml" in office.names:
            return powerpoint(office)
    fail("It isn't a PDF, Word, Excel or PowerPoint file.")


def main():
    args = json.load(sys.stdin)
    try:
        text = read(args)
    except subprocess.TimeoutExpired:
        fail("It took too long. Ask for fewer `pages`.")
    except (zipfile.BadZipFile, ET.ParseError, KeyError, ValueError, IndexError, RuntimeError, NotImplementedError, OSError) as e:
        fail(f"It can't be read, and may be damaged: {e}")
    print(text[:MOST_TEXT] + ("\n(The rest is left out: it's very long.)" if len(text) > MOST_TEXT else ""))


main()
