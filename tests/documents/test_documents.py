"""Run via tests/documents/run.sh in Debian trixie."""

import base64
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
import os
from pathlib import Path
import subprocess
import sys
import threading
from zipfile import ZipFile

from docx import Document
from openpyxl import load_workbook
from PIL import Image

root = Path(sys.argv[1]).resolve()
root.mkdir(parents=True, exist_ok=True)
generator = Path(__file__).resolve().parents[2] / "os/stage-agent/files/document.py"
home = root / "home"
home.mkdir(exist_ok=True)


def generate(format, spec, name=None, ok=True):
    path = root / (name or f"sample.{format}")
    command = [sys.executable, str(generator), format, str(path)]
    data = spec if isinstance(spec, bytes) else json.dumps(spec).encode()
    proc = subprocess.run(command, input=data, capture_output=True, check=True,
                          env={**os.environ, "HOME": str(home)})
    assert len(proc.stdout.splitlines()) == 1, proc.stdout
    reply = json.loads(proc.stdout)
    assert reply["ok"] is ok, reply
    if ok:
        assert reply == {"ok": True, "path": str(path), "bytes": path.stat().st_size}
    else:
        assert reply["error"]
    return path


def run(*args):
    return subprocess.check_output(args, stderr=subprocess.STDOUT, text=True)


secret = root / "private.png"
Image.new("RGB", (240, 120), "#a97135").save(secret)
Image.new("RGB", (240, 120), "#176b73").save(home / "illustration.png")
(home / "escape.png").symlink_to(secret)
(root / "link.docx").symlink_to(secret)
original = secret.read_bytes()
spec = {"title": "Operations review", "markdown": f"""## Delivery status

The **launch** is on schedule.

| Stream | Status |
| --- | --- |
| Documentation | Ready |
| Release | Planned |

<b>Literal markup</b>

![Outside](file://{secret})
![Network](https://example.invalid/never-fetch.png)
"""}
doc_path = generate("docx", spec)
doc = Document(doc_path)
assert doc.paragraphs[1].style.name == "Heading 2"
assert doc.tables[0].cell(1, 0).text == "Documentation"
assert any("<b>Literal markup</b>" in p.text for p in doc.paragraphs)
with ZipFile(doc_path) as archive:
    assert b"PAGE" in archive.read("word/footer1.xml")
    assert not any(name.startswith("word/media/") for name in archive.namelist())
generate("docx", spec, "link.docx", ok=False)
assert (root / "link.docx").is_symlink() and secret.read_bytes() == original
generate("docx", {}, ok=False)
generate("docx", b" " * (4 * 1024 * 1024 + 1), ok=False)
assert Document(doc_path).paragraphs[0].text == spec["title"]
assert not list(root.glob(".document-*"))

requests = []


class ImageHandler(BaseHTTPRequestHandler):
    def do_GET(self):
        requests.append(self.path)
        self.send_response(200)
        self.send_header("Content-Type", "image/png")
        self.end_headers()
        self.wfile.write(original)


with HTTPServer(("127.0.0.1", 0), ImageHandler) as server:
    thread = threading.Thread(target=server.serve_forever)
    thread.start()
    try:
        local = f"http://127.0.0.1:{server.server_port}/image.png"
        pdf_spec = {**spec, "markdown": spec["markdown"] + f"\n![Network probe]({local})\n"}
        pdf_path = generate("pdf", pdf_spec)
    finally:
        server.shutdown()
        thread.join()
assert requests == []
contents = run("pdftotext", str(pdf_path), "-")
assert "Delivery status" in contents and "<b>Literal markup</b>" in contents
assert contents.strip().endswith("1")
assert len(run("pdfimages", "-list", str(pdf_path)).splitlines()) == 2
run("pdftoppm", "-scale-to", "900", "-png", str(pdf_path), str(root / "pdf"))
encoded = base64.b64encode(original).decode()
embedded = generate("pdf", {"title": "Embedded image",
                            "markdown": f"![Embedded](data:image/png;base64,{encoded})"},
                    "embedded.pdf")
assert len(run("pdfimages", "-list", str(embedded)).splitlines()) > 2

deck = {"title": "Operations review", "subtitle": "Release readiness",
        "slides": [{"title": "Delivery status", "notes": "Speaker-only context",
                    "bullets": [f"Action item {index}" for index in range(1, 16)],
                    "image": "illustration.png",
                    "table": [["Stream", "Status"], ["Release", "Planned"]]}]}
ppt_path = generate("pptx", deck)
with ZipFile(ppt_path) as archive:
    slide_names = [name for name in archive.namelist()
                   if name.startswith("ppt/slides/slide") and name.endswith(".xml")]
    assert len(slide_names) == 5, slide_names
    assert any(b"<a:tbl>" in archive.read(name) and b'val="EAF2F4"' in archive.read(name)
               for name in slide_names)
    assert any(b"Action item 15" in archive.read(name) for name in slide_names)
    assert any(b"Speaker-only context" in archive.read(name) for name in archive.namelist()
               if name.startswith("ppt/notesSlides/notesSlide") and name.endswith(".xml"))
    assert any(name.startswith("ppt/media/") for name in archive.namelist())
for image in ["escape.png", str(secret), "https://example.invalid/a.png"]:
    generate("pptx", {"title": "Blocked", "slides": [{"title": "Image", "image": image}]},
             "blocked.pptx", ok=False)
slide_pdf = root / "slide-pdf"
slide_pdf.mkdir(exist_ok=True)
run("libreoffice", f"-env:UserInstallation={(root / 'lo-qa').as_uri()}",
    "--headless", "--convert-to", "pdf", "--outdir", str(slide_pdf), str(ppt_path))
run("pdftoppm", "-scale-to", "900", "-png", str(slide_pdf / "sample.pdf"), str(root / "slide"))
assert len(list(root.glob("slide-*.png"))) == 5

sheet = {"sheets": [{"name": "Totals", "columns": ["Input", "Value"], "widths": [24, 18],
                     "rows": [["=1+1", 12], ["+pending", 7], ["-pending", 3],
                              ["@pending", {"formula": "=SUM(B2:B4)"}]]}]}
book_path = generate("xlsx", sheet)
tab = load_workbook(book_path)["Totals"]
assert [tab[f"A{row}"].data_type for row in range(2, 6)] == ["s"] * 4
assert tab["A2"].value == "=1+1" and tab["B5"].data_type == "f"
assert tab["B5"].value == "=SUM(B2:B4)" and tab.freeze_panes == "A2"
for formula in ['=WEBSERVICE("https://example.invalid")', "=[outside.xlsx]Data!A1"]:
    sheet["sheets"][0]["rows"] = [[{"formula": formula}]]
    generate("xlsx", sheet, "blocked.xlsx", ok=False)

print(f"Four formats verified. Rendered PDF and slides in {root}.")
