#!/usr/bin/python3
"""Generate a document from bounded JSON on stdin."""

import base64
import html
import io
import json
import math
import os
from pathlib import Path
import re
import stat
import subprocess
import sys
import tempfile
import textwrap

MAX_INPUT = 4 * 1024 * 1024
MAX_IMAGE = 3 * 1024 * 1024
MAX_PIXELS = 8_000_000
MAX_OUTPUT = 64 * 1024 * 1024
INK = "17283A"
ACCENT = "176B73"


def string(value, limit):
    if not isinstance(value, str) or len(value) > limit:
        raise ValueError(f"Expected text of at most {limit} characters")
    if any(ord(char) < 32 and char not in "\t\n\r" for char in value):
        raise ValueError("Text contains an unsupported control character")
    return value


def array(value, limit):
    if not isinstance(value, list) or len(value) > limit:
        raise ValueError(f"Expected an array of at most {limit} items")
    return value


def markdown_body(spec):
    import markdown

    return markdown.markdown(
        html.escape(string(spec["markdown"], 200_000), quote=False),
        extensions=["tables", "fenced_code"],
    )


def raster(source):
    from PIL import Image

    with Image.open(io.BytesIO(source), formats=["PNG", "JPEG", "WEBP", "GIF"]) as image:
        if image.width * image.height > MAX_PIXELS:
            raise ValueError("Image has too many pixels")
        image.thumbnail((1600, 1600))
        result = io.BytesIO()
        image.convert("RGBA").save(result, format="PNG")
        result.seek(0)
        return result


def pdf_image(url, *args, **kwargs):
    from weasyprint.urls import URLFetchingError

    match = re.fullmatch(r"data:image/(?:png|jpeg|webp|gif);base64,([A-Za-z0-9+/=]+)", url)
    if not match or len(match[1]) > MAX_IMAGE * 4 // 3:
        raise URLFetchingError("Only bounded embedded raster images are allowed")
    try:
        image = raster(base64.b64decode(match[1], validate=True))
    except Exception as error:
        raise URLFetchingError("Invalid embedded image") from error
    return {"string": image.getvalue(), "mime_type": "image/png"}


def accent(spec):
    theme = spec.get("theme")
    value = theme.get("accent", ACCENT) if isinstance(theme, dict) else ACCENT
    if not isinstance(value, str) or not re.fullmatch(r"#?[0-9a-fA-F]{6}", value):
        raise ValueError("Theme accent must be a six-digit hex color")
    return value.lstrip("#")


def pdf(spec, out):
    from weasyprint import HTML

    title = html.escape(string(spec["title"], 300))
    color = accent(spec)
    HTML(string=f"""<!doctype html><html><head><meta charset="utf-8"><title>{title}</title>
    <style>
    @page {{ size: A4; margin: 22mm 21mm; @bottom-right {{
      content: counter(page); color: #516473; font-size: 9pt; }} }}
    body {{ font: 10.5pt/1.55 DejaVu Sans, sans-serif; color: #{INK}; overflow-wrap: anywhere; }}
    header {{font-size: 28pt; font-weight: bold; margin-bottom: 18pt;
      padding-bottom: 12pt; border-bottom: 2pt solid #{color}; }}
    h1,h2,h3,h4,h5,h6 {{ color: #{color}; break-after: avoid; line-height: 1.2; }}
    pre {{ white-space: pre-wrap; background: #f1f5f7; padding: 8pt; }}
    table {{ width: 100%; border-collapse: collapse; table-layout: fixed; }}
    th,td {{ padding: 6pt; border-bottom: 1px solid #ccd8dd; text-align: left; }}
    th {{ background: #{color}; color: white; }}
    tr:nth-child(even) {{ background: #f1f5f7; }}
    img {{ max-width: 100%; max-height: 190mm; }}
    </style></head><body><header>{title}</header>{markdown_body(spec)}</body></html>""",
         url_fetcher=pdf_image).write_pdf(out)


def docx(spec, out):
    from docx import Document
    from docx.oxml import OxmlElement
    from docx.oxml.ns import qn
    from docx.shared import Inches, Pt, RGBColor
    from lxml.html import fragment_fromstring

    document = Document()
    section = document.sections[0]
    section.left_margin = section.right_margin = Inches(0.85)
    normal = document.styles["Normal"]
    normal.font.name = "DejaVu Sans"
    normal.font.size = Pt(10.5)
    normal.font.color.rgb = RGBColor.from_string(INK)
    normal.paragraph_format.space_after = Pt(8)
    for name in ["Title", *(f"Heading {level}" for level in range(1, 7))]:
        document.styles[name].font.name = "DejaVu Sans"
        document.styles[name].font.color.rgb = RGBColor.from_string(accent(spec))
    title = string(spec["title"], 300)
    document.core_properties.title = title
    document.add_heading(title, 0)
    footer = section.footer.paragraphs[0]
    footer.alignment = 2
    field = OxmlElement("w:fldSimple")
    field.set(qn("w:instr"), "PAGE")
    footer._p.append(field)

    def inline(node, paragraph, bold=False, italic=False):
        bold = bold or node.tag in {"strong", "b"}
        italic = italic or node.tag in {"em", "i"}
        if node.tag == "br":
            paragraph.add_run().add_break()
        if node.tag == "img":
            paragraph.add_run(node.get("alt", ""))
        if node.text:
            run = paragraph.add_run(node.text)
            run.bold, run.italic = bold or None, italic or None
            if node.tag == "code":
                run.font.name = "DejaVu Sans Mono"
        for child in node:
            inline(child, paragraph, bold, italic)
            if child.tail:
                run = paragraph.add_run(child.tail)
                run.bold, run.italic = bold or None, italic or None

    def blocks(parent):
        for node in parent:
            tag = node.tag
            if tag == "table":
                rows = list(node.iter("tr"))
                columns = max(map(len, rows), default=0)
                if not 0 < columns <= 24 or len(rows) > 2000:
                    raise ValueError("Markdown table is too large")
                table = document.add_table(rows=0, cols=columns)
                table.style = "Light Shading Accent 1"
                for index, row in enumerate(rows):
                    target = table.add_row()
                    if index == 0:
                        target._tr.get_or_add_trPr().append(OxmlElement("w:tblHeader"))
                    for cell, source in zip(target.cells, row):
                        inline(source, cell.paragraphs[0], bold=index == 0)
            elif tag in {"ul", "ol"}:
                for item in node:
                    paragraph = document.add_paragraph(
                        style="List Bullet" if tag == "ul" else "List Number")
                    nested = [part for part in item if part.tag in {"ul", "ol"}]
                    for part in nested:
                        item.remove(part)
                    inline(item, paragraph)
                    blocks(nested)
            elif tag == "blockquote":
                blocks(node)
            elif tag != "hr":
                style = f"Heading {tag[1]}" if re.fullmatch(r"h[1-6]", tag) else None
                inline(node, document.add_paragraph(style=style))

    blocks(fragment_fromstring(markdown_body(spec), create_parent="div"))
    document.save(out)


def home_image(value):
    home = Path.home().resolve()
    path = Path(string(value, 1024))
    if path.is_absolute():
        path = path.relative_to(home)
    if not path.parts or ".." in path.parts:
        raise ValueError("Image must be in the agent home directory")
    flags = os.O_RDONLY | os.O_NOFOLLOW
    directory = os.open(home, flags | os.O_DIRECTORY)
    try:
        for part in path.parts[:-1]:
            child = os.open(part, flags | os.O_DIRECTORY, dir_fd=directory)
            os.close(directory)
            directory = child
        fd = os.open(path.name, flags | os.O_NONBLOCK, dir_fd=directory)
        with os.fdopen(fd, "rb") as image:
            info = os.fstat(image.fileno())
            if not stat.S_ISREG(info.st_mode) or info.st_size > MAX_IMAGE:
                raise ValueError("Image must be a bounded regular file")
            source = image.read(MAX_IMAGE + 1)
            if len(source) > MAX_IMAGE:
                raise ValueError("Image is too large")
    finally:
        os.close(directory)
    return raster(source)


def pptx(spec, out):
    from PIL import Image
    from odf import draw, presentation, style, table, text
    from odf.opendocument import OpenDocumentPresentation

    deck = OpenDocumentPresentation()
    title = " ".join(string(spec["title"], 300).split())
    layout = style.PageLayout(name="Wide")
    layout.addElement(style.PageLayoutProperties(
        pagewidth="13.333in", pageheight="7.5in", printorientation="landscape",
        margintop="0in", marginbottom="0in", marginleft="0in", marginright="0in"))
    deck.automaticstyles.addElement(layout)
    master = style.MasterPage(name="WideMaster", pagelayoutname=layout)
    deck.masterstyles.addElement(master)
    text_styles = {}
    slides = []
    fills = {}
    transparent = style.Style(name="TransparentFrame", family="graphic")
    transparent.addElement(style.GraphicProperties(
        fill="none", stroke="none", padding="0in"))
    deck.automaticstyles.addElement(transparent)

    def paragraph(value, size, color, bold):
        key = (size, color, bold)
        if key not in text_styles:
            typography = style.Style(name=f"Text{len(text_styles)}", family="paragraph")
            typography.addElement(style.TextProperties(
                fontfamily="DejaVu Sans", fontsize=f"{size}pt", color=f"#{color}",
                fontweight="bold" if bold else "normal"))
            deck.automaticstyles.addElement(typography)
            text_styles[key] = typography
        return text.P(stylename=text_styles[key], text=value)

    def frame(slide, x, y, width, height):
        shape = draw.Frame(stylename=transparent, x=f"{x}in", y=f"{y}in", width=f"{width}in", height=f"{height}in")
        slide.addElement(shape)
        return shape

    def box(slide, value, x, y, width, height, size, color=INK, bold=False):
        content = draw.TextBox()
        frame(slide, x, y, width, height).addElement(content)
        for line in value.split("\n"):
            content.addElement(paragraph(line, size, color, bold))

    def wrap(value, width):
        return [line for part in value.splitlines() or [""] for line in
                (textwrap.wrap(part, width=width) or [""])]

    def slide_for(heading, notes="", continuation=False):
        if len(slides) >= 300:
            raise ValueError("Presentation exceeds 300 pages")
        slide = draw.Page(name=f"Slide {len(slides) + 1}", masterpagename=master)
        slides.append(slide)
        deck.presentation.addElement(slide)
        if notes:
            note = presentation.Notes()
            slide.addElement(note)
            box(note, notes, .7, 2, 7, 5, 12)
        if heading is not None:
            lines = wrap(heading, 34)
            box(slide, "\n".join(lines), .72, .44, 11.9, 2.2,
                25 if len(lines) <= 4 else 17, ACCENT, True)
            if continuation:
                box(slide, "Continued", 10.1, 6.92, 1.8, .35, 10, ACCENT)
        box(slide, str(len(slides)), 12, 6.92, .65, .35, 10, ACCENT)
        return slide

    cover = slide_for(None)
    cover_lines = wrap(title, 34)
    cover_size = 36 if len(cover_lines) <= 4 else 22
    cover_y = 2.15 if len(cover_lines) <= 4 else .65
    box(cover, "\n".join(cover_lines), .72, cover_y, 11.9, 4.6, cover_size, ACCENT, True)
    subtitle = " ".join(string(spec.get("subtitle", ""), 240).split())
    subtitle_y = cover_y + len(cover_lines) * cover_size / 58 + .22
    box(cover, "\n".join(wrap(subtitle, 55)), .72, subtitle_y, 11.8, 1.5, 16)
    for item in array(spec["slides"], 100):
        heading = " ".join(string(item["title"], 200).split())
        notes = string(item.get("notes", ""), 10_000)
        continuation = False

        def next_slide():
            nonlocal continuation
            slide = slide_for(heading, notes if not continuation else "", continuation)
            continuation = True
            return slide

        lines = []
        for bullet in array(item.get("bullets", []), 150):
            wrapped = wrap(string(bullet, 1500), 47)
            lines.extend(["• " + wrapped[0], *("   " + line for line in wrapped[1:])])
        for offset in range(0, len(lines), 12):
            box(next_slide(), "\n".join(lines[offset:offset + 12]),
                .8, 2.7, 11.8, 4.15, 16)
        if item.get("image"):
            image = home_image(item["image"])
            with Image.open(image) as pixels:
                width, height = pixels.size
            image.seek(0)
            scale = min(11.7 / width, 4.05 / height)
            width, height = width * scale, height * scale
            href = deck.addPicture(f"Pictures/slide-{len(slides)}.png",
                                   "image/png", image.read())
            frame(next_slide(), (13.333 - width) / 2, 2.65, width, height).addElement(
                draw.Image(href=href, type="simple", show="embed", actuate="onLoad"))
        if item.get("table") is not None:
            rows = item["table"]
            if isinstance(rows, dict):
                rows = [rows["columns"], *array(rows["rows"], 300)]
            rows = array(rows, 301)
            if not rows:
                raise ValueError("Presentation table needs a header")
            columns = len(array(rows[0], 8))
            if not columns or any(len(array(row, 8)) != columns for row in rows):
                raise ValueError("Presentation table must be rectangular")
            wrapped_rows = []
            for row in rows:
                wrapped = [wrap(string(str(cell), 250), max(8, 95 // columns)) for cell in row]
                height = max(map(len, wrapped)) * .23 + .12
                if height > 2:
                    raise ValueError("Presentation table cell is too long")
                wrapped_rows.append((wrapped, height))
            header, *data = wrapped_rows
            chunks = [[header]]
            remaining = 4.1 - header[1]
            for row in data:
                if row[1] > remaining:
                    chunks.append([header])
                    remaining = 4.1 - header[1]
                chunks[-1].append(row)
                remaining -= row[1]
            for chunk in chunks:
                slide = next_slide()
                cell_width = 11.7 / columns
                grid = table.Table()
                frame(slide, .8, 2.65, 11.7, sum(height for _, height in chunk)).addElement(grid)
                column_style = style.Style(name=f"Columns{len(slides)}", family="table-column")
                column_style.addElement(style.TableColumnProperties(columnwidth=f"{cell_width}in"))
                deck.automaticstyles.addElement(column_style)
                for _ in range(columns):
                    grid.addElement(table.TableColumn(stylename=column_style))
                for index, (row, height) in enumerate(chunk):
                    row_style = style.Style(name=f"Row{len(slides)}_{index}", family="table-row")
                    row_style.addElement(style.TableRowProperties(rowheight=f"{height}in"))
                    deck.automaticstyles.addElement(row_style)
                    grid_row = table.TableRow(stylename=row_style)
                    grid.addElement(grid_row)
                    for lines in row:
                        fill = ACCENT if index == 0 else ("EAF2F4" if index % 2 else "FFFFFF")
                        if fill not in fills:
                            shading = style.Style(name=f"Fill{fill}", family="table-cell")
                            shading.addElement(style.TableCellProperties(
                                backgroundcolor=f"#{fill}", padding="0.04in"))
                            deck.automaticstyles.addElement(shading)
                            fills[fill] = shading
                        cell = table.TableCell(stylename=fills[fill])
                        grid_row.addElement(cell)
                        for line in lines:
                            cell.addElement(paragraph(line, 11, "FFFFFF" if index == 0 else INK,
                                                      index == 0))
        if not continuation:
            next_slide()
    with tempfile.TemporaryDirectory(prefix="piagent-slides-") as directory:
        root = Path(directory)
        source = root / "deck.odp"
        deck.save(str(source))
        completed = subprocess.run(
            ["libreoffice", f"-env:UserInstallation={(root / 'profile').as_uri()}",
             "--headless", "--convert-to", "pptx", "--outdir", directory, str(source)],
            capture_output=True, timeout=90, check=False,
        )
        converted = root / "deck.pptx"
        if completed.returncode or not converted.is_file():
            raise ValueError("LibreOffice could not export the presentation")
        color_slide_tables(converted, out)


def color_slide_tables(source, out):
    # Impress exports ODF table fills as theme colors. Set the editable
    # DrawingML cells explicitly so the palette survives a round trip.
    from lxml import etree
    from zipfile import ZipFile

    namespace = "{http://schemas.openxmlformats.org/drawingml/2006/main}"
    with ZipFile(source) as original, ZipFile(out, "w") as result:
        for entry in original.infolist():
            data = original.read(entry)
            if re.fullmatch(r"ppt/slides/slide[0-9]+\.xml", entry.filename):
                slide = etree.fromstring(data)
                tables = slide.findall(f".//{namespace}tbl")
                for grid in tables:
                    for index, row in enumerate(grid.findall(f"{namespace}tr")):
                        color = ACCENT if index == 0 else ("EAF2F4" if index % 2 else "FFFFFF")
                        for cell in row.findall(f"{namespace}tc/{namespace}tcPr"):
                            fill = cell.find(f"{namespace}solidFill")
                            if fill is None:
                                fill = etree.SubElement(cell, f"{namespace}solidFill")
                            for child in list(fill):
                                fill.remove(child)
                            etree.SubElement(fill, f"{namespace}srgbClr", val=color)
                if tables:
                    data = etree.tostring(slide, encoding="UTF-8", xml_declaration=True)
            result.writestr(entry, data)


def formula(value):
    from openpyxl.formula import Tokenizer

    expression = string(value, 1024)
    if not expression.startswith("=") or len(expression) < 2:
        raise ValueError("Formula must start with = and contain an expression")
    functions = {"SUM", "AVERAGE", "MIN", "MAX", "COUNT", "COUNTA", "ROUND", "IF",
                 "AND", "OR", "NOT", "ABS", "SUMIF", "COUNTIF", "IFERROR"}
    reference = r"(?:(?:[A-Za-z0-9_.]+|'(?:[\w .-]|'')+')!)?"
    reference += r"\$?[A-Za-z]{1,3}\$?[1-9][0-9]{0,6}(?::\$?[A-Za-z]{1,3}\$?[1-9][0-9]{0,6})?"
    for token in Tokenizer(expression).items:
        if token.type == "FUNC" and token.subtype == "OPEN":
            if token.value[:-1].upper() not in functions:
                raise ValueError("Formula uses an unsupported function")
        if token.subtype == "RANGE" and not re.fullmatch(reference, token.value):
            raise ValueError("Formula references must point to local cells")
    return expression


def xlsx(spec, out):
    from openpyxl import Workbook
    from openpyxl.styles import Alignment, Font, PatternFill
    from openpyxl.utils import get_column_letter

    book = Workbook()
    book.remove(book.active)
    sheets = array(spec["sheets"], 32)
    if not sheets:
        raise ValueError("Workbook needs at least one sheet")
    total = 0
    for source in sheets:
        name = string(source["name"], 31)
        if not name or name.startswith("'") or name.endswith("'") or name.lower() in {
            title.lower() for title in book.sheetnames
        }:
            raise ValueError("Sheet names must be valid and unique")
        sheet = book.create_sheet(name)
        headers = array(source["columns"], 128)
        rows = array(source["rows"], 50_000)
        widths = array(source.get("widths", []), len(headers))
        total += len(headers) * (len(rows) + 1)
        if not headers or total > 200_000:
            raise ValueError("Workbook has an invalid column or cell count")
        for row_number, values in enumerate([headers, *rows], 1):
            for column, value in enumerate(array(values, len(headers)), 1):
                cell = sheet.cell(row_number, column)
                if row_number == 1:
                    cell.value = string(value, 1000)
                    cell.data_type = "s"
                    cell.fill = PatternFill("solid", fgColor=ACCENT)
                    cell.font = Font(name="DejaVu Sans", bold=True, color="FFFFFF")
                elif isinstance(value, dict) and set(value) == {"formula"}:
                    cell.value = formula(value["formula"])
                elif isinstance(value, str):
                    cell.value = string(value, 32767)
                    cell.data_type = "s"
                elif value is None or type(value) in (bool, int, float):
                    if type(value) in (int, float) and not math.isfinite(value):
                        raise ValueError("Spreadsheet numbers must be finite")
                    cell.value = value
                else:
                    raise ValueError("Invalid spreadsheet cell")
                if row_number > 1:
                    cell.font = Font(name="DejaVu Sans", size=10, color=INK)
                    if row_number % 2 == 0:
                        cell.fill = PatternFill("solid", fgColor="EEF4F6")
                cell.alignment = Alignment(vertical="center", wrap_text=True)
        for index, label in enumerate(headers):
            width = widths[index] if index < len(widths) else min(38, max(15, len(label) + 4))
            if type(width) not in (int, float) or not 4 <= width <= 100:
                raise ValueError("Column widths must be between 4 and 100")
            sheet.column_dimensions[get_column_letter(index + 1)].width = width
        sheet.row_dimensions[1].height = 28
        sheet.freeze_panes = "A2"
        sheet.auto_filter.ref = sheet.dimensions
    book.save(out)


def write_atomic(path, writer, spec):
    directory = os.open(path.parent, os.O_DIRECTORY | os.O_RDONLY)
    staging = None
    try:
        def check_destination():
            try:
                info = os.stat(path.name, dir_fd=directory, follow_symlinks=False)
            except FileNotFoundError:
                return
            if not stat.S_ISREG(info.st_mode):
                raise ValueError("Output destination must be a regular file")
        check_destination()
        # Anchor creation and replacement to the same directory even if it moves.
        fd, staging_path = tempfile.mkstemp(prefix=".document-", dir=f"/proc/self/fd/{directory}")
        staging = Path(staging_path).name
        with os.fdopen(fd, "w+b") as out:
            writer(spec, out)
            size = out.tell()
            if not 0 < size <= MAX_OUTPUT:
                raise ValueError("Generated document exceeds the output size limit")
            out.flush()
            os.fsync(out.fileno())
        check_destination()
        os.replace(staging, path.name, src_dir_fd=directory, dst_dir_fd=directory)
        staging = None
        return size
    finally:
        if staging is not None:
            os.unlink(staging, dir_fd=directory)
        os.close(directory)


def main():
    writers = {"docx": docx, "pdf": pdf, "pptx": pptx, "xlsx": xlsx}
    try:
        if len(sys.argv) != 3 or sys.argv[1] not in writers:
            raise ValueError("Usage: document.py <docx|pdf|pptx|xlsx> <output path>")
        raw = sys.stdin.buffer.read(MAX_INPUT + 1)
        if len(raw) > MAX_INPUT:
            raise ValueError("JSON input exceeds 4 MiB")
        spec = json.loads(raw)
        if not isinstance(spec, dict):
            raise ValueError("Expected a JSON object")
        path = Path(sys.argv[2])
        size = write_atomic(path, writers[sys.argv[1]], spec)
        result = {"ok": True, "path": sys.argv[2], "bytes": size}
    except Exception as error:
        result = {"ok": False, "error": str(error)[:500] or type(error).__name__}
    print(json.dumps(result))


if __name__ == "__main__":
    main()
