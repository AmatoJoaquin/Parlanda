"""Convierte los SVG de esta carpeta en lo que usa la app: iconos.ttf y parlanda.ico.

pip install fonttools shapely svgelements pymupdf
python assets/iconos.py

Los nombres de ICONS van en el orden de `mod icon`, en src/ui.rs.
"""
import struct
from pathlib import Path
from xml.etree import ElementTree

import pymupdf
from fontTools.fontBuilder import FontBuilder
from fontTools.pens.ttGlyphPen import TTGlyphPen
from shapely.geometry import LineString, MultiPolygon, Polygon
from shapely.ops import unary_union
from svgelements import Circle, Path as Line, Rect

HERE = Path(__file__).parent
ICONS = ("mic mic-off sound sound-off copy done remove warning screen full small download settings send "
         "open shut camera video minimize maximize restore hand board pen eraser undo trash").split()
FIRST, UNITS, SCALE = 0xE000, 2400, 100
SVG = "{http://www.w3.org/2000/svg}"


def lines(node):
    tag, at = node.tag.removeprefix(SVG), {k: v for k, v in node.attrib.items() if k in "d cx cy r x y width height rx"}
    shape = {"path": lambda: Line(at["d"]), "circle": lambda: Line(Circle(**at)), "rect": lambda: Line(Rect(**at))}[tag]()
    for part in shape.as_subpaths():
        points = []
        for piece in Line(part):
            name = type(piece).__name__
            if name == "Move":
                points.append(piece.end)
            else:
                steps = 1 if name in ("Line", "Close") else 24
                points += [piece.point(i / steps) for i in range(1, steps + 1)]
        yield [(p.x, p.y) for p in points]


def area(node, style):
    """La superficie pintada: los trazos se convierten en contornos."""
    style = style | {k: node.get(k) for k in ("fill", "stroke", "stroke-width") if node.get(k)}
    if node.tag == SVG + "mask":
        return Polygon()
    if len(node) or node.tag == SVG + "g":
        return unary_union([area(child, style) for child in node])
    found = []
    for points in lines(node):
        if style.get("fill") != "none":
            found.append(Polygon(points).buffer(0))
        if style.get("stroke", "none") != "none":
            found.append(LineString(points).buffer(float(style["stroke-width"]) / 2, quad_segs=12))
    return unary_union(found)


def glyph(name):
    root = ElementTree.parse(HERE / "iconos" / f"{name}.svg").getroot()
    holes = unary_union([area(n, {}) for m in root.iter(SVG + "mask") for n in m if n.get("stroke")])
    whole = unary_union([area(g, {}).difference(holes) if g.get("mask") else area(g, {}) for g in root])
    pen = TTGlyphPen(None)
    whole = whole.simplify(0.012)
    for shape in whole.geoms if isinstance(whole, MultiPolygon) else [whole]:
        for ring, clockwise in [(shape.exterior, True), *((r, False) for r in shape.interiors)]:
            points = [(round(x * SCALE), round((24 - y) * SCALE)) for x, y in ring.coords[:-1]]
            if Polygon(points).exterior.is_ccw == clockwise:
                points.reverse()
            pen.moveTo(points[0])
            for point in points[1:]:
                pen.lineTo(point)
            pen.closePath()
    return pen.glyph()


def font():
    build = FontBuilder(UNITS, isTTF=True)
    build.setupGlyphOrder([".notdef", *ICONS])
    build.setupCharacterMap({FIRST + i: name for i, name in enumerate(ICONS)})
    glyphs = {".notdef": TTGlyphPen(None).glyph()} | {name: glyph(name) for name in ICONS}
    build.setupGlyf(glyphs)
    # El segundo número es dónde empieza el dibujo: con 0, se corre hasta el borde izquierdo.
    build.setupHorizontalMetrics({name: (UNITS, getattr(drawn, "xMin", 0)) for name, drawn in glyphs.items()})
    build.setupHorizontalHeader(ascent=UNITS, descent=0)
    build.setupNameTable({"familyName": "Parlanda Iconos", "styleName": "Regular"})
    build.setupOS2(sTypoAscender=UNITS, sTypoDescender=0, usWinAscent=UNITS, usWinDescent=0)
    build.setupPost()
    build.font["head"].created = build.font["head"].modified = 0  # Mismo dibujo, mismo archivo.
    build.font.recalcTimestamp = False
    build.save(HERE / "iconos.ttf")


def logo():
    page = pymupdf.open(HERE / "logo.svg")[0]
    sizes, pictures = [16, 20, 24, 32, 40, 48, 64, 128, 256], []
    for size in sizes:
        zoom = size / page.rect.width
        pictures.append(page.get_pixmap(matrix=pymupdf.Matrix(zoom, zoom), alpha=True).tobytes("png"))
    at, table = 6 + 16 * len(sizes), b""
    for size, picture in zip(sizes, pictures):
        table += struct.pack("<BBBBHHII", size % 256, size % 256, 0, 0, 1, 32, len(picture), at)
        at += len(picture)
    (HERE / "parlanda.ico").write_bytes(struct.pack("<HHH", 0, 1, len(sizes)) + table + b"".join(pictures))


font()
logo()
