# Changelog

## 2026-12-08

- CLAUDE: Whether a face's embedded spline fits its boundary is measured on every boundary point, not on a sample of about 24; nine cable grommet parts took a spline that misses one vertex by 1.06 mm, refinement stalled and the parts grew by 38 % (now filled from their boundary as before, 29 % smaller files)
- CLAUDE: A spline edge curve that does not run through the edge's vertices is reported (`ACIS face with an edge curve not read`) and the edge drawn straight, a closed one dropped with its loop (a hole it bounds is filled); its vertices were projected onto it and the edge drawn along a curve that is not its own, without a note. A curve misses a vertex if it stays more than 20 times the body tolerance from it, so a correct edge on an approximation coarser than that is drawn the same way (no drawing of the comparison has either)
- CLAUDE: An intcurve's 3D curve is read only from its own slot; for inline blend edges written without one, a 2D curve or the ball's centre curve further on was taken (23 edges in three drawings): a cable pass-through came out up to 0.88 mm off the reference with two faces filled from their boundary only (now 0.38 mm, its blend edges reported as not read where they cannot be evaluated)
- CLAUDE: A face with a boundary point that ear clipping left out of every triangle and could not put into a triangle side (the tip of a spike the boundary runs out and back along) is reported (`ACIS face with a boundary point left out of its triangles`); it was dropped without a note (106 faces in 40 drawings of the comparison; output unchanged)
- CLAUDE: Whole tori and spheres (faces without loops) take their body's tolerance from their size and start from a grid as fine as the tolerance needs (at least 16 x 16 on a sphere, 32 steps a turn on a torus); a body of one whole torus got the 0.1 mm floor, and the forced refinement rounds refined a slender torus's tube along with its ring: a ring of a tube 30 times thinner than it had about seven times the triangles it now has
- CLAUDE: Whether a pipe (a blend saved as its spine only) fits its face's boundary is measured on every boundary point, not on a sample of about 48, as for embedded splines; the radius still comes from the sample. A face with a point off the tube by more than 10 times the tolerance is filled from its boundary whatever the point's position
- CLAUDE: A pipe round a closed spine whose seam lies on a tight corner (a ring blend round a rounded rectangle) is closed; the spine's end tangents differed by the curvature times their difference step and it was taken as open, so the blend's seam face could fold
- CLAUDE: A torus face bounded by its own parameter lines (a pipe elbow between two tube circles, a rounded edge between two ring circles, a rounded corner) starts from a grid in its parameters, its steps along the ring and round the tube each sized for the tolerance, and its boundary points used as they are; bisecting its ear-clipped boundary refined both ways alike and gave an elbow about three times the triangles it needs. In the comparison 4,347 such faces (as of the fixes below) went from 1.31 to 0.65 million triangles, and 202 of them that bisection had left more than the tolerance off the surface now keep it
- CLAUDE: The torus grid start measures its cells the way refinement does (the surface at the chord's uv midpoint, at both ends of the tube's range too); a second-order estimate left ladder diagonals 0.06 % over the tolerance, refinement split them and kept splitting: a 2 mm round on a 0.5 m rim went from 1,282 to 6,912 triangles (now 1,280; the ear-clipped start gave 2,804)
- CLAUDE: Refinement only splits a torus face's grid start, also after a round that split something; the whole face was flipped towards Delaunay after each such round, which joined points further apart than a cell (a grid with two edges just over the tolerance went from 260 to 448 triangles, now 262). The grid's cells are also measured at the tube's equators, and a strip next to a loop is no longer widened past the tolerance; in the comparison the grid faces refinement still splits fell from 52 to 14
- CLAUDE: A torus face bounded by parameter lines but less than ten tolerances wide along its ring starts from its boundary again: the grid's ladders fanned each tube arc's points to one inner point, triangles standing in the tube's cross-section (1.34 times the area of a strip one tolerance wide)
- CLAUDE: A torus patch's width for that rule is measured along its ring, not straight across: a patch round the whole ring (its two ends the same points) measured nothing and lost its grid (1.19 tolerances off the torus on its boundary's start)
- CLAUDE: A debug build no longer panics (integer overflow) welding a vertex with an infinite coordinate; it reports `non-finite number in the converted geometry` as release builds did
- CLAUDE: GEO coordinates are written without trailing zeros (`0.5`, `1`, `0` for `0.50000`, `1.00000`, `0.00000`), as some of the reference GEO files print them; the values read back are the same. In samples of 200 files per manufacturer the zeros were 0.6 to 5 % of the bytes
- CLAUDE: GEO output writes a position once where several corners print the same (glTF splits vertices per normal and per primitive, and the writer printed them all: a box had 24 vertices, now 8; reference GEO files differ in this, some share vertices across hard edges, others keep a vertex per side of a hard edge; GEO carries no normals, and how a reader shades a shared vertex is up to the reader), and leaves out triangles with two corners at one printed position (no area). In the comparison the vertices fell to 0.66 of before (0.49 to 0.79 by manufacturer), 16,727 of 24.35 million triangles were left out (at most 0.39 % of a manufacturer's), and the GEO files went from 1,338 to 1,136 MB together with the trimmed zeros (the manufacturer at 1.18 times its reference files is now at 0.93). Otherwise the triangles as printed positions are the same as before in all 15,120 files (triangles without area are left out). OBJ output is unchanged
- CLAUDE: `--seriesdwg` without `--block` also takes the named blocks that only model space inserts: block libraries that lay their articles out in model space (an INSERT of each, next to labels) were refused as "not a series DWG". Blocks another block or a layout inserts stay out as before; drawings with an empty model space give the same files
- CLAUDE: Surfaces of revolution (a line or an ellipse turned about an axis: `rot_spl_sur`, SAT 4.0 `rotsur`) are evaluated from their profile and axis as an exact rational B-spline; without an approximation saved in the drawing their faces were filled from their boundary only (61 faces in 27 files of the comparison, now 1, whose surface is read but whose triangulation falls back). A face bounded by its parameter lines on one starts from the torus face's grid. Tube handles came out up to 11 mm off their reference and now within 0.66 mm. Their files grow where a handle's tube face ends in a cut across the tube that is not a parameter line: the grid does not take it, and refinement from the boundary gives about 2,700 triangles for such a face, as it would on a torus (23 files, 2.8 to 10 times their bytes, 2.4 to 11 times their reference); three frames with tube elbows shrink by 21 to 28 %, a curved rail by 87 %
- CLAUDE: A surface of revolution whose profile touches its axis (a sphere's or a dome's half circle) is exact where it does: the control points on the axis had weight 1 all along the turn instead of the turn's arc weights, and the surface left a sphere by up to 7.7e-4 of its radius (within the tolerance, but eating up to 0.4 of it). No face of the comparison has such a profile

## 2026-12-07

- CLAUDE: dwg2gltf writes OFML .geo and .obj files (--format geo|obj, or by the -o extension)
- CLAUDE: --list-blocks prints a drawing's named blocks; --block picks the blocks --seriesdwg converts
- CLAUDE: A --format that contradicts the -o file's extension is an argument error (exit 2); it was ignored before
- CLAUDE: Plain SURFACE entities (AcDbSurface) of drawings before R2013 are converted; they were skipped with "no ACIS data" (LibreDWG patch)
- CLAUDE: A face on a spindle torus that ends in the point where the torus meets its axis (a glide's dome) is tessellated as the dome it is; it was filled flat from its circle ("ACIS face filled from its boundary only")
- CLAUDE: Wide cylinder walls and bands (round cabinet sides, the edge of a round plate) are triangulated as the strip between their two edges; they came out dented, with facets up to 17 mm into the wall, or with up to 35 times the triangles, because the Delaunay flips stopped early. A face whose triangles cannot all be flipped is reported ("ACIS face triangulation not flipped to Delaunay")
- CLAUDE: Cylinder and cone faces are refined with long triangles along their axis: long thin rods and bars, and short wide faces with a notch, reach the tolerance; refinement stopped early on them and left stretches of a rod a polygon of a few sides
- CLAUDE: A cylinder band whose edge runs along its seam for a stretch (a tap's body where the outlet meets it) is cut open elsewhere; it was triangulated with a fallback and spilled
- CLAUDE: Sphere faces that run up to the pole are tessellated over it where the pole vertex lies a hair off the pole (bodies a little off their own centres): they spilled over their edge (a handle's slot ends) or were filled from their boundary only
- CLAUDE: A flat face with a hole close to its rim (a glide's base) no longer covers part of the hole: the curved edges whose sampled points made the face's loops cross are sampled finer ("ACIS face triangulated with a fallback")
- CLAUDE: Pipe faces (sweeps) are no longer reported as "ACIS face triangulation not flipped to Delaunay" when their flips do end Delaunay: an edge flipped away may now be made again a few times on curved faces
- CLAUDE: Sum surfaces (ACIS `sum_spl_sur`, a curve swept along a line: 348 narrow strips of one clip) are tessellated on the surface; their faces were filled from their boundary only, with about 160 triangles each, and the clip came out eight times the reference's size
- CLAUDE: Curved edges no longer than the absolute tolerance (0.1 mm) and within it are one segment, not eight, and edges up to 0.2 or 0.4 mm long two or four: tiny faces, and faces filled from their boundary only (162 triangles each before, however small), get few triangles; the clip above is now smaller than the reference's file
- CLAUDE: Refinement takes a point for a pole by the same test as the loop mapping (a quarter turn, or a quarter of the u range where u is not periodic, moves it by at most 1e-6 of the face's size); on a narrow face it took points up to about the tolerance off the axis for the pole
- CLAUDE: A flat face whose loops still cross after its curved edges were sampled finer is reported (`ACIS face loops left crossing each other`), and every edge sampled finer for it goes back to its first sampling; one finer edge could stay and its neighbour faces changed for nothing
- CLAUDE: A face whose refinement stopped converging is reported as `ACIS face left coarser than the tolerance (refinement stopped converging)`, one that used up its refinement rounds as `ACIS face left coarser than the tolerance (refinement rounds used up)`; both were reported as refined to the triangle limit, which only some of them were
- CLAUDE: Solids written by the ODA ACIS builder (AutoCAD 2018+ drawings of ACIS 218 and 223) are read; their `int64_attrib` records made the whole solid "unreadable ACIS data" (42 drawings of one manufacturer, 41 of them empty)
- CLAUDE: A face with an edge whose curve could not be read is reported (`ACIS face with an edge curve not read (edge drawn straight or dropped)`); such an edge came out straight, or a closed one vanished with its loop (an elliptic band's bottom ring became a full disc), without a note
- CLAUDE: Edges whose curve is a 2D curve on a surface (ACIS `par_int_cur`, written by the ODA ACIS builder without a 3D curve) follow the surface; they were drawn straight, which flattened a panel's curved profile at one end and twisted it, and covered openings in a front panel. Of 3,110 faces with such edges in the real-drawing comparison 394 were left with the note after this change (other kinds of curve, or a curve that does not meet its vertices); 305 faces had the note, for all reasons, after the other fixes of 2026-12-07
- CLAUDE: Sum surfaces whose profile is a curve on a surface (`par_int_cur`) are tessellated on the surface; a curved panel's four faces were filled from their boundary only and came out twisted, up to 3.2 mm off the reference (now 0.4 mm)
- CLAUDE: Edges along a rolling-ball blend's contact with its support (ACIS `blend_int_cur` at the blend's edge) follow the support; such a closed edge vanished with its loop, so an elliptic plate band's bottom ring (0.017 m²) came out as the full disc of 2.24 m² and its rounded outer edge broke up
- CLAUDE: A sum surface swept from a closed curve (the inner wall of an elliptic plate's band) is closed round; the wall got no triangles at all, without a note
- CLAUDE: Only the bodies an ACIS stream lists as its entities are drawn; further bodies that nothing points to (2 or 5 in four hanging-frame drawings, up to 10 times the reference's area) are left out and counted as skipped
- CLAUDE: A sphere face whose boundary runs through both of the sphere's poles (the hemispherical tip of a knob) is no longer drawn as the whole sphere plus the face, a third of it inside out; seven drawings of control knobs had their tips three times too large
- CLAUDE: The contact curve of a rolling-ball blend whose other support is a curve (a lock's rounded ring, five drawings) is read; the torus face next to it was filled flat over its neighbour
- CLAUDE: A pipe or rolling-ball blend round a closed centre curve (a blend all round a ring) is closed round; its face came out as overlapping layers of the tube (a lock's rounded ring, 4 times its area) or needed a fallback (an elliptic plate's rounded edge)
- CLAUDE: A polygon whose reflex corner lies on a diagonal (a notch reaching to the middle of a plate's face) is no longer filled over the notch; the face was drawn as its convex hull, flagged as a fallback
- CLAUDE: A boundary point left out of a face's triangles is only inserted into a triangle side it lies on; the tip of a spike in a face's outline was joined to a distant side, and the face got triangles outside it (a lock bar's cylinder, flagged as a fallback)
- CLAUDE: A face whose triangles have no area although its boundary is larger than the tolerance is reported (`ACIS face drawn without area (its boundary spans more than the tolerance)`); such faces got no triangles without a note; they still get none, only the note is new (27 faces in 11 drawings of the comparison, 21 of them cones; their cause is not investigated)
- CLAUDE: A pipe or rolling-ball blend round a closed centre curve that does not lie in a plane (a round all along a cylinder-cylinder junction) is closed round too; it was taken as open, and its face folded (a quarter tube round an uneven ring came out at 2.8 times its area, triangulated with a fallback)

## 2026-12-02

- Large drawings are written about 50x faster on Windows and with far less memory (LibreDWG patch for the encoder's buffer sizing and growth)
- gltf2dwg keeps the glTF alpha mode (BLEND, MASK with its cutoff) in the material archive, so see-through textures such as chair nets stay see-through after DWG and back
- dwg2gltf makes a texture with transparent pixels a cut-out (MASK) or see-through (BLEND) material when the drawing does not say, as for DWGs of other OFML exporters

## 2026-11-26

- LibreDWG updated to upstream master `0459dc33` (2026-11-26, before 0.15): later security fixes in the section readers, extruded, revolved and swept surfaces decoded in full upstream
- gltf2dwg writes compressed DWG files: a single box takes about 6 KB instead of about 300 KB
- R2013+ drawings no longer lose their solids when the size of the first ACIS stream in a data segment starts with the padding byte 0x62
- LibreDWG patches reduced: the R2010+ section size patch and the fix for objects over 0x7fff bytes are dropped (upstream writes the same), the surface patch only covers LOFTEDSURFACE; a two-line patch keeps the build without the DXF writer compiling
- Tests for MESH objects over 0x7fff bytes and for counts over the old encoder limits

## 2026-11-07

- Version 0.2.0
- The three.js loader is prepared for npm as `@jamie-io/three-dwg-loader`
- Release workflow: a tag v* builds the command line tools and the C library for Linux (x86_64, aarch64), Windows (x86_64) and macOS (arm64, x86_64) into a draft GitHub release
- Demo site laid out like a CAD program: menus, toolbar, sample tree with the DWG versions, property grid, command line with the converter output and commands, cursor coordinates
- Demo site: help texts rewritten in plain wording and moved into a Help dialog
- Demo site redesigned: dimensions, feature edges, view presets and a units menu in the viewer; a panel with the converter's report and decoded LibreDWG warnings
- Demo site: each test drawing in all seven DWG versions, with its mesh measured in the browser and checked against the right answer
- Demo site: what is converted, what is left out and how it is tested, with the test report's counts filled in at build time
- Demo site: round-trip samples (Khronos CC0 models written by gltf2dwg), compared with their source
- BricsCAD corpus report refreshed for the current converter
- ACI 7 ("white/black") is written black, the foreground color on a light background as in plots and OFML viewers; true color white stays white
- Materials in DWG R14 to 2004 files are read from their `RTMaterial` XDATA; such drawings came out untextured and white
- Texture images embedded on their own (EDWG_TEXTURE_DICT, without a material archive) are used; such materials came out untextured. Textures of AutoCAD materials without a material archive are projected in drawing units, as AutoCAD applies their transform (they were 1000x too large in millimeter drawings)
- Delphi viewer example: silhouette lines, order-independent x-ray, line widths and sizes that follow the DPI, snapping to arc midpoints and circle centers, drawings converted on a worker thread, themed controls

## 2026-11-06

- QA: `qa.py run --list FILE` checks only the listed DWGs, `--settle SECONDS` skips DWGs still being written, `--group-names TSV` shows display names for groups in the report and collages
- QA: results of older runs with a `folder` column are read as `group`, so diffs work across them
- QA: tools can add their own sections to a run's report (`report.build(extra_sections=...)`, `report.add_section`)
- The drawing builder of the integration tests (`Doc`, `tempdir`) is in `tests/common/mod.rs`, usable by other test crates
- Drawings with many entities with material mappers convert much faster: each texture projection frame is found again by a hash lookup instead of a comparison with every frame so far
- Pre-2004 drawings with many polyface meshes or polylines convert in seconds instead of minutes: the vertices of each polyline are no longer looked up by scanning the whole drawing
- Delphi example: a Direct3D 11 viewer on dwg2gltf.dll (`examples/delphi/viewer`) with shaded, edge, hidden-line, wireframe and x-ray modes, instanced drawing, measuring with snapping, material presets and a block tree, built and tested by `scripts/build-delphi-viewer.sh`
- ACIS curved faces take far fewer triangles where the surface parameterisation is stretched (spline surfaces, some tori): refinement works in the surface's own metric, and conversions of such drawings run many times faster
- ACIS faces whose boundary runs along a spline's domain edge no longer show gaps from folded triangles along that edge
- scripts/build-dll.sh builds dwg2gltf.dll for Windows without the build machine's paths in it
- QA runs compare only drawings whose GLB changed, start with the slowest drawings and use all cores when memory allows
- C interface: dwg2gltf.dll / libdwg2gltf.so (`crates/dwg2gltf-capi`, `include/dwg2gltf.h`) with the scene as arrays for native viewers (meshes, instance tree, materials, textures, warnings, bounds) and the GLB
- Visible-edge extraction per mesh (boundary, non-manifold and crease edges), used by the C interface
- Delphi unit for the C interface (`bindings/delphi/Dwg2Gltf.pas`), C and Delphi examples, `scripts/test-delphi.sh`
- Demo site for GitHub Pages: open DWG files in 3D in the browser (converted locally by the WebAssembly loader), with a gallery of test drawings; built by `scripts/build-pages.sh`
- The WebAssembly module no longer contains the build machine's source paths
- First public release
