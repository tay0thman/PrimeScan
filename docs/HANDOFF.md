# PrimeScan: point cloud to Rhino and Revit

Handoff report for Claude Code. The project was called scan2prim until 2026-12-27. The command is still `s2p`, and so are the names of the crates.
Author: Tay Othman. Date: 2026-12-26, version 1.0.0 on 2026-12-28.

PrimeScan is a personal project of Tay Othman, run on a personal account, repository and computer: https://github.com/tay0thman/PrimeScan

**How to use this file:** save it in the new repo as `docs/HANDOFF.md`, paste section 11 into `CLAUDE.md`, then start with the prompt in section 12.

## 1. Summary

The goal is a fast local tool that reads existing-building laser scans (E57, about 25 GB), splits them by floor, separates building elements, and pushes fitted geometry to Rhino and Revit on a typical PC.

- **Realistic now:** streaming a 25 GB file, floor splitting, and fitting pipes and ducts.
- **Not reliable yet:** automatic AI separation of every requested class.
- **Main competitor:** ClearEdge3D EdgeWise already extracts pipe, duct, conduit, cable tray, walls and structure [1]. A third-party page listed the Lite version at $1,995/year in November 2026 [2].
- **Where this tool could win:** fully local processing, direct Rhino output, Unistrut, and configurable Revit type mapping.

**Recommendation:** build the Rust engine as a command-line tool first, then the live viewer on top of its tiles. Add AI only after the geometry pipeline beats the gate in section 8.

## 2. Requested scope and where it lands

| Requested | Plan | Phase |
|---|---|---|
| Rust engine | Yes | v1 |
| Split by floor | Geometry, with manual override | v1 |
| Pipes | Cylinder fitting | v1 |
| Ducts | Rectangular fitting; round ducts are told from pipes by their surroundings | v1 |
| Conduit, bollards, window mullions | Told from pipes where the scan gives reasons to; from 2" up (added 2026-12-26) | v1 |
| Rhino NURBS | RhinoCommon importer | v1 |
| Revit DirectShape | Revit API importer, plus optional native pipes and ducts | v1 |
| Floors, ceilings, walls, windows, doors, columns | Plane and profile fitting (moved up from v2 on 2026-12-26, see section 8, stage A) | v1 |
| Connected ducts and pipes: missed runs, elbows, offsets, tees | Runs first, then what joins them (stage B, 2026-12-26) | v1 |
| Hangers, unistrut, cable tray, conduit rows and bends | Geometry (stage B) | v1 |
| Light fixtures, parking spaces, stairs, railings, equipment, beams, sprinklers | Geometry and scan color (stage C) | v1 |
| Processing on the GPU | Requested 2026-12-27: the GPU does the work, with as little load on the CPU as possible. Today the GPU only draws the viewer. Stage D, which follows stage C without a stop at its gate, as requested: all work per point on the GPU; the CPU reads files and steers | v1 |
| An E57 file per category | `s2p export`, and a button in the viewer (2026-12-26) | v1 |
| Conduit packed edge to edge | Geometry first, AI second | v2 |
| AI classification | Separate process, after the gate in section 8 | v2 |
| Furniture, junk | Label only, do not model | v2 |
| Live viewer with a layer toggle per item type | `wgpu`; reads the tiles and `elements.json`, which includes the levels | v1 |


## 3. Decisions

**Set by Tay**
- The Revit importer uses the standard Revit API only. No pyRevit library in it.
- It reaches Revit through the MCP server of pyRevit, not through Rhino.Inside.Revit, to keep the number of programs small. If that server is missing or off, a wizard helps to find out why (added 2026-12-26).
- Bollards, round ducts, window mullions and conduit are not to be listed as pipes (added 2026-12-26).
- Python files start with the UTF-8 encoding line and `# Author: Tay Othman`.
- Input is E57 at about 25 GB, on a typical PC.
- This is a personal project, on a personal account, repository and computer (decided 2026-12-28).
- The main use is AEC. A live viewer with a layer toggle for each item type is required (added 2026-12-26, moved up from v3).
- The viewer shows feet and inches by default, with metric as an option. Stored files stay in meters (added 2026-12-26).
- The PCs it is made for have an NVIDIA discrete graphics card with at least 8 GB of memory (added 2026-12-26).
- "Analyze current scan" in the viewer only looks inside the limit box, if there is one (added 2026-12-26).
- A saved project has the analysis (JSON) and the geometry, with the original scan as an option (added 2026-12-26).
- The viewer requires a graphics card with at least 8 GB, keeps 4 GB of it free by default, and uses the rest for the scan (added 2026-12-26).


**Proposed, not yet confirmed**
- Command line before viewer, geometry before AI.
- The Rust engine writes JSON. Rhino and Revit importers only read that JSON.
- The Rhino and Revit importers are Python and share the file that reads `elements.json`. This avoids building a separate Revit add-in for each .NET version (Revit 2027 moved to .NET 10 [3]).
- DirectShape is the Revit default, as requested. Native `Pipe` and `Duct` creation is a switch.

## 4. Measured: E57 in Rust

I benchmarked the pure-Rust `e57` crate 0.11.15 on synthetic files (XYZ, RGB, 16-bit intensity) using a 2.1 GHz cloud CPU with files cached in memory. Re-run this on a real scan before relying on it.

| XYZ storage | Bytes/point | Points in 25 GB | Decode, 1 thread | Time for 25 GB |
|---|---|---|---|---|
| Scaled integer, 0.1 mm | 12.9 | 1.93 billion | 7.4 M pts/s | 4.4 min |
| 32-bit float | 17.1 | 1.46 billion | 6.4 M pts/s | 3.8 min |
| 64-bit float | 29.1 | 0.86 billion | 5.5 M pts/s | 2.6 min |

What this means for the design:
- Times are decode only. Tile writing and disk speed add to them. Embedded photos reduce the point count.
- A reader handle serves one scan at a time. Open one reader per scan to run in parallel.
- A unified single-scan E57 therefore decodes on one thread. Plan for it.
- 12-byte tile records need about 10–23 GB of disk, and twice that while ingest runs.

Verified pattern (compiled and run on a 3-scan file):

```rust
let scans = E57Reader::from_file(path)?.pointclouds();
let counts: Result<Vec<u64>> = scans.par_iter().map(|pc| {
    let mut file = E57Reader::from_file(path)?; // one reader per scan
    let mut n = 0u64;
    for p in file.pointcloud_simple(pc)? {
        if let CartesianCoordinate::Valid { .. } = p?.cartesian { n += 1; }
    }
    Ok(n)
}).collect();
```

## 5. Architecture

```
scan file (E57, LAS, LAZ, PLY, PCD, PTS, PTX, text)
  -> ingest    decode, apply scan pose, shift origin, write 4 m tiles
  -> thin      1 cm voxel copy with normals
  -> levels    floors from horizontal surfaces -> levels.json (user-editable)
  -> fit       pieces found on thinned points, joined into runs, measured on all points
               -> elements.json: ducts, then everything round, then the building
        -> export        an E57 file per item type
        -> save          a project folder: elements.json, levels.json, model.sat, scan if wanted
        -> label         sorts the points of each tile by item type
        -> s2p-view      live viewer, can stay open during all steps
        -> Rhino importer (RhinoCommon)
        -> Revit importer (Revit API, sent to Revit through the MCP server of pyRevit)
```

- **Workspace:** `s2p-core` (library), `s2p-cli` (the `s2p` command), `s2p-view` (the viewer), `importers/` (Python), `testdata/` (small synthetic files only).
- **v1 crates, confirmed to build together:** `e57` 0.11, `rayon` 1.12, `clap` 4.6, `nalgebra` 0.35, `kiddo` 6.4, `memmap2` 0.9, `serde`, `serde_json`, `anyhow`.
- **Viewer (v1):** `eframe` 0.38 with `wgpu` 30, which is the version `eframe` needs.
  - Showing a scan only reads the work folder and takes no lock. It checks for changes about once a second.
  - Buttons run the same steps as the command line, in the background: "Open scan..." (ingest), "Open project...", "Analyze current scan" (`fit all`), "Save project..." and "Export E57..." (the types whose points are shown). They can be stopped (added 2026-12-26).
  - It draws the points that matter for the view, fewer while moving on slow cards, and loads the rest of the scan in the background until its memory limit.
  - Limit box, as in ReCap: arrows on its six sides are dragged with the left mouse button, and it can be turned to line up with the building. Points and fitted elements outside are hidden, never deleted (added 2026-12-26).
  - Tape measure ("Measure", M): from place to place (F), or locked to X, Y or Z (keys X, Y, Z; the same key again frees it). A dashed line leads from the end of a locked tape to the place that was clicked. Overhead clearance (C) goes from the floor up to the lowest thing over it; a click on something overhead measures down from it. The list can be copied into a spreadsheet. Measurements stay until they are removed or another project is opened; they are not saved (added 2026-12-27).
  - Walking: the arrow keys up and down walk at eye height (1.65 m), left and right turn, Shift is faster, Page Up and Page Down change floors. It follows the floor, steps and ramps. With Ctrl, the arrows step sideways and move the eyes up and down without turning, between 0.2 m over the floor and the slab above; in a drawing and from outside, they pan (added 2026-12-27).
  - The categories are sorted by name. Each can become a ghost: one slider sets how transparent all ghosts are, and points inside a ghosted solid stay visible (added 2026-12-27).
  - "Open scan..." takes all formats. If a file does not say its units, the viewer asks and shows how large the building would be in each (added 2026-12-27).
  - 3D mice by 3Dconnexion move the view, with or without the maker's driver. By default the cap holds the building; it can also fly the viewer. Speed and directions are under "3D mouse" in the side panel, which only shows when one is connected. Only the window in front reacts (added 2026-12-27).
  - The memory limit is what Windows offers the program, minus the 4 GB to keep free. It shrinks when Rhino or Revit need memory. Windows also reserves system memory for everything on the card, so the viewer stops when less than 8 GB of that would be left.
  - `s2p-view <work folder> --benchmark` measures speed on any PC.
- **Later:** `ort` 2.0 for ONNX is still a release candidate.
- **Tile record (12 bytes):** XYZ inside the tile as 3 x `u16` at 0.1 mm, scan index as `u16`, RGB as 3 x `u8`, intensity as `u8`. Points are shuffled inside each tile, so the first N are a fair sample for the viewer. The file format is described in `s2p-core/src/tile.rs`.
- **Item types:** each tile stores its points grouped by item type, with the count per type in its header, so the viewer reads only the types that are shown. Points are shuffled within each group. `s2p label` does the grouping from an `elements.json` file: a point belongs to the nearest element surface within 20 mm. `s2p fit` does this at its end, so the viewer can show or hide the points of each type.
- **Tile format 3** has room for more item types. Format 2 is still read. Viewers from before it cannot show folders that were analyzed since. Work folders from before the viewer have to be ingested again with `--restart`.
- **Thinned copy (`thin/`):** one point per cubic centimeter: the average position of the points there, the direction of the surface around it, and how flat that surface is. If the scan states where the scanner stood, the direction points to that side. The format is described in `s2p-core/src/thin.rs`. Labeling does not affect it.
- **`levels.json`:** floors in meters, at the heights of the scan file. The list under `levels` is for editing; `detected` keeps what the tool found, so any difference counts as a change by hand. A changed file is never overwritten, except with `s2p levels --reset`. The viewer shows changes within about a second.
- **`s2p fit all`, `fit ducts`, `fit pipes`, `fit building`:** thins the scan and finds the floors first if that was not done yet. `all` fits the rectangular ducts first, because a pipe-like run that ends in one is probably a duct. `pipes` finds everything round. `building` comes last, and turns unsure round ducts that go from floor to ceiling into columns. `fit ducts` or `fit pipes` alone can list those again; `fit building` settles it. Each replaces its own earlier results in `elements.json` and keeps all other elements. If the earlier results came from somewhere else, such as a file edited by hand, the old file is kept as `elements.previous.json`.
- **`--box x,y,z,length,width,height[,angle]`:** limits any `fit` to a box, in meters. Elements whose middle is outside stay as they are, with their ids. The levels are always those of the whole scan.
- **`s2p export --out <folder>`:** writes an E57 file per item type, or per type and level with `--by-level`. All points are written, also those without a type, with color and intensity. Positions are those of the original file, to 0.1 mm.
- **`s2p save --out <folder>`:** `elements.json`, `levels.json` and `model.sat`, an ACIS file with every element as an exact solid (meters, Z up, at the place it has in the original scan). With `--scan <file>` also the scan file and the tiles, so that the project can be analyzed again. The scan has to be the one the work folder was made from.
- **`s2p score <found> <truth>`:** compares the pipes and ducts in two element files: length found, share of correct results, distance between centerlines, and diameters. The truth is a generated room, or an area modeled by hand.
- **Ingest runs in two steps:** each scan is decoded into its own temporary file, then those files are merged into tiles. The work folder briefly needs twice the tile size.
- **Restartable:** each stage writes a manifest and skips finished work. Ingest resumes per scan and per tile. The `e57` crate cannot start partway through a scan, so an interrupted unified scan is decoded again from its start.

## 6. Algorithm notes

- **Levels:** horizontal surfaces are joined into sheets on a 20 cm grid. A floor is a height where sheets that face up, with at least 2.0 m of room and something overhead, cover the most area. Floors are at least 2.2 m apart and have at least 10 m² and 5% of the largest floor. The highest one without anything above it is the roof. Large surfaces that were left out are listed with the reason.
  - **Up or down** comes from the scanner positions. Merged scans often state a position where no scanner stood. The tool notices that, then judges by the free space above and below, and says so.
  - **Left out on purpose:** desks, stair landings, raised areas, the ground outside, shelf tops, and mirror images of ceilings in polished floors.
  - **Limits:** names are simply numbered from the lowest floor up, so a basement becomes Level 1. Split levels less than 2.2 m apart need a hand edit. A user edit to `levels.json` always wins.
- **Pipes:** wherever the surface curves in the thinned scan, the directions of the points give an axis and a radius. This guess is followed along its axis as far as the scan supports it. Pieces on one line with the same size are joined across gaps of up to 1.5 m, measured on every point of the full scan, extended while the points go on, and split where the pipe bends by more than 10 mm. Pipes can run in any direction.
  - **What is rejected:** arcs of less than 90 degrees, arcs of less than 120 degrees on short pieces, surfaces that go straight on where a pipe would curve away (corners, duct edges), bumps on a flat surface (wheel stops), and points that scatter more than the scanner does.
  - **Confidence** goes from 0 to 1 and adds up how much of the circle is visible, the length, how round it is, and how much of the length has points. It is not a probability. Sort by it to review the weakest results first.
  - **Limits:** outside diameters from 51 mm (2") to about 680 mm. Upright cylinders thicker than 380 mm are counted as columns and left out. In tight rows of pipes, some are missed. Elbows, tees and valves are not modeled yet, so runs end shortly before them.
- **Types of round things:** a cylinder alone does not tell what it is, so its surroundings are used. Reasons for and against are added up and passed on along connected runs. `class_confidence` says how clear the answer is.
  - **Bollard:** stands on a floor, 0.5 to 1.6 m high, with clear space around it and nothing on top.
  - **Round duct:** size (sheet metal comes in whole inches), changes of size along the run, no twin next to it, or an end in a rectangular duct.
  - **Conduit:** three or more side by side, bends with a radius of 2.6 diameters or more, and an outside diameter that conduit has.
  - **Mullion:** upright, with a pane or louvers through it, or with level bars to both sides at two or more heights.
  - **Left out and counted:** posts, table legs, gas bottles, rounded corners of walls and vehicles, and rows of conduit or cable that touch.
  - **Limits:** conduit and steel pipe have the same outside diameters, so without bends or rows the answer stays unclear. Conduit packed edge to edge is left out. Ladders, sign posts and trees can still be listed as pipes.
- **Ducts:** level flat pieces of the thinned scan are joined into sides, and sides that are square to each other into boxes. A box is measured on every point of the full scan. `observed_faces` lists the sides that were seen; the others are inferred.
  - **What is rejected:** boxes that are part of a ceiling, wall or floor, and boxes closed at both ends, such as light fixtures and cabinets.
  - **Limits:** upright rectangular ducts are not searched. Ducts of which only one side can be seen are missed. Where a side is not seen, the size can be wrong.
- **Building:** each level is searched by itself, from its floor to the next one.
  - **Walls:** upright faces of the thinned scan are traced on a 25 mm grid from above. Two that face away from each other, 5 to 65 cm apart, make a wall; others become a wall of which one face was seen. `observed_faces` says which. The thickness is then inferred, 15 cm if nothing else is known. Pieces on one line are joined across gaps of up to 1 m, listed in `unseen`, and ends are extended to the walls they meet.
  - **Doors and windows** are holes in the picture of a wall, with a clear edge around. Bars, frames and a closed leaf may be in them. From the floor up it is a door, or a window if there are bars and nothing solid. Wider than 2.6 m it has the kind `wide opening`. Posts divide neighboring ones. A long row of windows is one window.
  - **Columns** are round, or upright boxes with at least three sides (kind `pier` if they stand in a wall). `capital` widens at its top; the shape is only the shaft.
  - **Floors and ceilings** are level sheets with an outline that follows the walls. Heights differ in real buildings, so `relief` keeps the measured ones on a 1 m grid. Kinds of ceilings are `suspended`, `exposed` (the lower side of the floor above) and `drop panel`. The importers leave out exposed ones, because the floor above is the same body.
  - **Limits:** curved walls become short straight ones. Walls lower than 2.2 m are left out. A wall seen from one side only, with nothing behind it, can be a shelf or a large machine. Louvers and equipment in windows can split them. Slopes are not searched, except as relief.
- **Fittings:** infer elbows, tees and reducers from how runs meet. Do not classify them directly (see section 9).
- **Sizes:** keep the measured outside diameter and the snapped nominal size as separate fields. `nominal` is a steel pipe or copper tube size within 2 mm or 1% of the measured one, and is left out if there is none. Insulated pipe measures oversize, so its nominal size can be missing or wrong. `insulated` stays null, because the scan does not show it.
- **Hidden work:** nothing above a hard ceiling is in the scan. Never extend geometry into unseen space without flagging it.

## 7. Data contract: `elements.json`

Units are meters, Z up. World position = local position + `origin_shift`. The Revit importer divides by 0.3048 to get feet. `z_ceiling` is null where no ceiling was seen, as on a roof. `unseen` lists the stretches of a run without points, in meters from its start; there, the geometry is inferred. It is left out if there are none (new in 0.1.2). `class_confidence` says from 0 to 1 how clear the class is; it is left out if there was nothing to decide (new in 0.1.3, with the classes `bollard` and `mullion`).

New in 0.1.4: `kind` is the sort within a class, such as `suspended`. `host` is the wall of a door or window; its shape is the box to cut out. Walls and openings are boxes, with `width` as the thickness. The shape `slab` has an `outline` (counterclockwise), `holes` (clockwise), the height of its `top`, its `thickness`, and `relief`: millimeters above the typical height of the seen side, or null, along x and then y.

New in 0.1.5: `parts` are more bodies of the same element, such as the cap of a column. `connects` lists the elements it is joined to, such as the runs at both ends of an elbow. `review` is there where an AI review changed something: `by` whom, `was` for the class before if it was another one, and `why`. New classes: `equipment`, `air_terminal`, `sprinkler` and `railing`.

New in 0.1.6: the classes `parking_space`, `stair` and `vehicle`. A parking space is a thin `slab` between two painted lines, which are the first and third side of its outline; `relief` follows the slope of the deck. A flight of a stair is one element: `shape` is the lowest step, `parts` are the others, and `rise` and `run` in `size` are the height and depth of each step. A landing is a `slab` with the kind `landing`.

New in 0.1.7: `review` can hold a `question` for a person, the types that come into question (`or`), and `checked`, which is true once a person has decided. `was` is the class that the search had given.

New in 0.1.8: `detail` holds the solids of the detailed model: `bodies`, each with a `role`, a `shape`, and a `basis` of `measured`, `catalog` or `inferred`, with a `source` in words for sizes that were not measured. `replaces` says whether they stand in for `shape` and `parts` or are added to them. `cut` is the hole that a door or window with its frame needs in the wall. `shape` and `parts` stay as they are, and only they are used to sort points and to score. The new shape `profile` is an `outline` with `holes`, pushed along a line in any direction.

**To check:** an element needs a look if `confidence` or `class_confidence` is below 0.7, or if there is a question about it, until a person has checked it. The command line and both importers use the same rule.

```json
{
  "schema_version": "0.1.8",
  "source": { "file": "scan.e57", "scan_count": 42, "points_read": 1460000000 },
  "units": "m",
  "origin_shift": [0.0, 0.0, 0.0],
  "levels": [
    { "id": "L1", "name": "Level 1", "z_floor": 0.0, "z_ceiling": 2.74, "origin": "auto" }
  ],
  "elements": [
    {
      "id": "pipe-000001",
      "class": "pipe",
      "level": "L1",
      "shape": { "type": "cylinder", "start": [1.2, 4.0, 3.1], "end": [7.8, 4.0, 3.1], "radius": 0.0302 },
      "size": { "measured_od": 0.0604, "nominal": "NPS 2", "insulated": null },
      "fit": { "rms": 0.002, "inliers": 4210, "arc_deg": 165, "confidence": 0.91 },
      "unseen": [[2.1, 2.6]],
      "class_confidence": 0.86,
      "method": "geometry"
    },
    {
      "id": "duct-000001",
      "class": "duct",
      "level": "L1",
      "shape": { "type": "box", "start": [2.0, 6.0, 3.3], "end": [9.0, 6.0, 3.3], "width": 0.61, "height": 0.305, "up": [0, 0, 1] },
      "observed_faces": ["bottom", "left", "right"],
      "fit": { "rms": 0.004, "inliers": 18200, "confidence": 0.84 },
      "method": "geometry"
    },
    {
      "id": "window-000001",
      "class": "window",
      "level": "L1",
      "host": "wall-000004",
      "shape": { "type": "box", "start": [3.0, 0.0, 1.5], "end": [4.2, 0.0, 1.5], "width": 0.12, "height": 1.2, "up": [0, 0, 1] },
      "fit": { "rms": 0.0, "inliers": 0, "confidence": 0.95 },
      "method": "geometry"
    },
    {
      "id": "ceiling-000001",
      "class": "ceiling",
      "kind": "suspended",
      "level": "L1",
      "shape": {
        "type": "slab", "outline": [[0, 0], [5, 0], [5, 4], [0, 4]], "top": 2.74, "thickness": 0.02,
        "relief": { "origin": [0, 0], "step": 1.0, "columns": 5, "mm": [0, 2, null, -3, 1] }
      },
      "observed_faces": ["bottom"],
      "fit": { "rms": 0.003, "inliers": 90210, "confidence": 0.96 },
      "method": "geometry"
    }
  ]
}
```

**Rhino importer (`importers/import_to_rhino.py`):** run it in Rhino 8 or newer and choose the `elements.json` of a work folder. It needs `s2p_elements.py` next to it, which reads and checks the file and is shared with the Revit importer.

- Each element becomes a closed solid. Walls have holes for their doors and windows. A door as high as its wall leaves two solids. Position = (local position + `origin_shift`) x the units of the document, which is where Rhino's own E57 import puts the scan. A document without units, or with custom ones, is refused.
- Layers are `PrimeScan > level > class`. Results to check go to their own red layer, such as `Pipes to check`. Colors and settings of layers that already exist are kept.
- User text on each object: `s2p_id`, `s2p_source`, `s2p_class`, `s2p_level`, `s2p_measured_od`, `s2p_nominal`, `s2p_confidence`, `s2p_class_confidence`, `s2p_inferred` (stretches the scan does not show), and for ducts `s2p_width`, `s2p_height` and `s2p_seen_sides`.
- Importing the same scan again asks first, then replaces the earlier elements, including any changes made to them. Everything else stays. One undo takes an import back.
- Tests: `python -m unittest discover -s importers/tests` needs no Rhino. `importers/tests/run_in_rhino.py` and `check_in_rhino.py` run inside Rhino; the second one compares the elements with a scan that Rhino imported itself.

**Revit importer (`importers/import_to_revit.py`):** open the project in Revit, then run `python import_to_revit.py <work folder>`. It lists what each mode would make without changing anything, asks for the mode, and sends the import to Revit. Revit asks for approval before it keeps the result.

- **Parts:** `import_to_revit.py` asks and reports. `pyrevit_mcp.py` talks to the MCP server of pyRevit 7 and holds the wizard. `s2p_revit.py` runs in Revit and uses only the standard Revit API. `s2p_elements.py` reads the file, and `s2p_update.py` pairs it with what is in the project. No Rhino and no extra add-in is needed.
- **Wizard:** it checks in this order that pyRevit is installed, has an MCP server, has it switched on, that Revit is open, answers, has a project open, and allows changes. For the first thing missing it says what to do, and checks again on Enter. It changes no settings. `--check` runs only this.
- **Privacy:** the server is reached through a pipe on this PC that only the same Windows user can open. While it is switched on, any program of that user can run Python in Revit, so keep the approval setting on.
- **Position:** the origin of the scan goes to the internal origin of the project. If the scan is more than 10 miles from there, as with survey coordinates, the shared coordinates of the project are used. If that does not help either, the import is refused.
- **Shapes (DirectShape):** exactly as measured, walls with holes for doors and windows, in the category of the element, or in Generic Models where Revit does not allow shapes in that category.
- **Native:** real pipes and ducts. A pipe gets a standard size only if a pipe type of the project has it and its outside is within the tolerance of the measured one; otherwise it gets the measured diameter. The scan does not show what flows in a pipe, so all go into one system, "Other" if there is one. Upright or tilted rectangular ducts and all other types, also walls and floors, come in as shapes.
- **Levels:** a native element belongs to the highest level of the project below it. No levels are made.
- **Comments** of each element: id, level, "to check" if so, and the facts, always with the measured size. The filter `PrimeScan to check` colors those elements red in the active view.
- **Updating:** importing the same scan again changes the elements that are there, so they keep their Revit ids, tags and dimensions. What the file has no longer, or what is left out, is deleted; what was deleted in Revit comes back. An element is only new in Revit if its way (shape, pipe, duct) or category changed. One that was moved or edited by hand in Revit stays so until it changes in the file. `s2p_update.py` finds the earlier element by its id and place, since a new search counts anew.
- **Leaving out:** `--without wall` and `--without-level L2`, both repeatable. `--box` only touches what is in it. Elements that someone else uses in a workshared project are left alone and counted.
- **Workset:** everything goes to the workset `PrimeScans`, which is made if missing. Only a project with worksharing has worksets. The importer never switches worksharing on, since that cannot be undone; it says how instead.
- **Pinned:** every element is pinned, so it cannot be moved or deleted by accident in Revit. An update unpins, changes and pins it again, and also pins those that were unpinned by hand.
- **From the viewer:** "Send to Revit..." runs the same importer, which is built into the program and unpacked to `%LOCALAPPDATA%/PrimeScan/importers`. It needs Python 3.9 or newer. Types whose model is switched off, and levels that are switched off, are left out; the dialog names them. These switches are not saved with a project.
- Tests: `python -m unittest discover -s importers/tests` needs no Revit. `importers/tests/run_in_revit.py` runs the rest in a real Revit, in new projects.
- Autodesk positions DirectShape for cases without enough information to make a real element [5], so native mode is the better long-term target for pipes and ducts.

## 8. Milestones and gates

Targets are proposed starting points. Adjust them after milestone 0.

| # | Deliverable | Done when |
|---|---|---|
| 0 | Baseline, no code | One cleared scan (section 10) run through EdgeWise, and one mechanical area modeled by hand as ground truth |
| 1 | `ingest` | 25 GB file completes under 8 GB RAM; valid points in = points out; resumes after a kill |
| 1b | Live viewer | A 25 GB scan orbits at 30 frames per second or better on a typical PC (NVIDIA, 8 GB); layers toggle by scan, level and item type |
| 2 | `thin`, `levels` | Correct floors on the test scan; manual override works |
| 3 | `fit pipes` | On pipes 2" and up: at least 75% of run length found, at least 80% of results correct, centerline within 10 mm |
| 4 | Rhino importer | Geometry overlays the scan at the right position and scale |
| 5 | `fit ducts`, Revit importer | Both Revit modes work; undo removes everything in one step |
| 6 | **Gate** | Compare with EdgeWise on time and corrections needed. Stop, or continue to AI and v2 |

**Milestone 1 status (2026-12-26): done.** Measured on a 16-core Ryzen 9 5950X with NVMe. The generated files were cached in memory and ran under an enforced 8 GB limit:

| File | Points | Time | Peak memory |
|---|---|---|---|
| Generated, 25 GB, one unified scan, 64-bit float | 860 million | 1 min 53 s | 2.5 GB |
| Generated, 25 GB, 24 scans, scaled integer | 1.93 billion | 45 s | 4.6 GB |
| Cleared project scan, 17.9 GB, 2 merged scans | 638 million | 50 s | not measured |

A run killed after 16 of 24 scans and resumed gave identical tiles.

**Milestone 1b status (2026-12-26): built, still to be confirmed on a typical PC.** Measured in the real window on an NVIDIA A40 with a 60 Hz display, tiles not cached:

| | Generated, 1.93 billion points | Generated, 860 million points | Project scan, 638 million points |
|---|---|---|---|
| First picture after start | 0.7 s | 0.6 s | 0.6 s |
| Full detail after start | 0.9 s | 0.8 s | 1.6 s |
| Turning, outside and inside | 60 frames per second | 59 to 60 frames per second | 60 frames per second |
| Whole scan on the card | after 20 s, 21.6 GB | after 15 s, 9.6 GB | after 14 s, 7.1 GB |
| RAM in use | 0.3 GB | 0.3 GB | 0.3 GB |

With the memory limit of an 8 GB card, on the A40, the 1.93 billion point scan used 3.5 GB, and full detail after a jump to another place took up to 0.1 s. That shows the memory is enough, not how fast an office card draws.

**Milestone 2 status (2026-12-26): built. The floors of the project scan still need to be confirmed by someone who knows the building.**

| | `thin` | `levels` | Peak memory | Floors |
|---|---|---|---|---|
| Generated, 1.93 billion points | 27 s | 1 s | 1.8 GB | Both exact to 1 mm |
| Generated, 860 million points, no scanner positions | 19 s | 1 s | 1.6 GB | Both exact to 1 mm |
| Project scan, 638 million points | 53 s | 5 s | 1.8 GB | 4 found; plan cuts at those heights show floors |

Random generated buildings with one to five stories, mezzanines, stairs, ramps, desks, roofs, outside ground and mirror images: 50 of 50 new ones had every floor within 10 mm. In the batches used while tuning, single misses remained where a mirrored ceiling fell next to a real mezzanine. To repeat: `S2P_SEEDS=100..125 cargo test --release -p s2p-core --test levels survey -- --ignored --nocapture`.

**Milestone 3 status (2026-12-26): built. The targets are met on generated rooms. On the project scan there is no known answer to compare with, so the numbers there are a judgment by eye.**

40 new generated mechanical rooms, not used while tuning, with 1 to 3 mm of noise, insulation, racks, ducts, hangers and hidden parts:

| | Target | Result |
|---|---|---|
| Visible run length found | at least 75% | 87.9% of 4,216 m |
| Results that are correct | at least 80% | 96.4% of 723 |
| Centerline | within 10 mm | 1.0 mm typical, 95% within 2.8 mm |
| Outside diameter | | 90% between 2.5 mm too small and 1.9 mm too large |

| `fit pipes`, scan already thinned | Time | Peak memory | Found |
|---|---|---|---|
| Project scan, 638 million points | 2 min 0 s | 2.6 GB | 1,647 straight runs, 5,019 m, on all four levels |
| Generated, 1.93 billion points | 15 s | 4.5 GB | All 9 pipes |

- **By eye on the project scan:** of 108 random results drawn as cross-sections, 83 were clearly round and fitted well, 8 were unclear and 17 were wrong. Among the 71 with a confidence of 0.7 or more, 3 were wrong. Results at or above 0.7 make up 85% of the length found.
- **Not measured there:** how much of the real pipe length was found. A plan view shows most ceiling piping covered, with gaps in tight rows. An area modeled by hand (milestone 0) and `s2p score` would settle it.
- **Easier than real:** the generated rooms are simpler than a real building. The first version scored 94% correct on the rooms used for tuning and still gave mostly false results on the project scan. Check any change on both.
- To repeat on 30 rooms: `cargo test --release -p s2p-core --test pipes survey -- --ignored --nocapture`.

**Milestone 4 status (2026-12-26): done in Rhino 9.4 on Windows. Not yet tried in Rhino 8, which is not installed on this PC.**

In each check, Rhino loaded the scan with its own E57 importer, and the elements were imported into the same document. Then the shift, turn and scale that would still improve the match were computed. "Off" is the largest of these together at any element.

| Scan | Units of the document | Off by at most |
|---|---|---|
| Generated, three posed scans, no noise, known elements | meters, feet, inches, millimeters | 0.01 mm |
| Generated, 512 km and 4,123 km from the origin, 1.5 mm noise, fitted pipes | meters, feet | 0.36 mm |
| Project scan, all 638 million points, 1,647 fitted pipes | feet | 0.24 mm |

- The check also moves and enlarges the elements by a few millimeters on purpose, and fails unless it measures that change to within 0.5 mm.
- Importing the 1,647 pipes takes less than a second. Rhino needed 5 to 6 minutes and up to 56 GB of memory to load the whole project scan, which is too much for many PCs. A lighter copy of the scan for Rhino is not planned yet.
- One undo removes a whole import. Importing again asks, then replaces.
- A picture in Rhino of one corridor of the project scan shows the pipes on the scanned ones. It also shows results that are wrong or missing: some light tubes came out as pipes, and a stretch of one pipe was missed.

**Milestone 5 status (2026-12-26): the fitting is built and measured. The Revit importer is built, but it has not yet run in Revit through the MCP server of pyRevit, so the milestone is still open.**

30 new generated rooms with ducts, pipes and bollards, not used while tuning:

| | Length found | Results that are correct | Center, 95% within |
|---|---|---|---|
| Rectangular ducts | 77.0% of 1,071 m | 81% of 143 | 10.1 mm |
| Round ducts | 68.9% of 343 m | 84% of 45 | 2.3 mm |
| Pipes | 84.5% of 654 m | 75% of 109 | 2.7 mm |
| Bollards | 77.3% of 48 m | 100% of 34 | 2.8 mm |

A result is correct only if its type is correct too. Pipes missed the 80% of milestone 3 here, because these rooms mix pipes with round ducts of similar sizes on purpose.

- **Rooms with pipes only**, 30 new ones: 76.9% of the length found, 98.8% correct. Before the types were told apart, it was 87.9% and 96.4% on 40 others. In the ten weakest rooms, 29 of the 33 results with another type were pipes of 240 to 370 mm, now called round ducts. More than half of those are marked to check.
- **Project scan, `s2p fit all`:** 3 min 11 s, 2.9 GB of memory. Everything round used to be listed as 1,647 pipes.

| | Results | Length | To check |
|---|---|---|---|
| Rectangular ducts | 63 | 189 m | 24 |
| Round ducts | 179 | 816 m | 67 |
| Pipes | 1,046 | 3,500 m | 407 |
| Bollards | 71 | 80 m | 7 |
| Conduit | 8 | 7 m | 7 |
| Mullions | 3 | 6 m | 3 |

- Left out there: 50 columns or tanks, 159 posts, legs and bottles, 137 rounded edges, 44 rows of conduit or cable that touch, and 1,489 boxes that belong to the building or to equipment.
- There is no known answer for the project scan. By eye on samples, most round ducts and all bollards looked at were right. Ladders, sign posts and a tree are still among the pipes.
- To repeat: `cargo test --release -p s2p-core --test ducts survey -- --ignored --nocapture`.

Reference point: a 2018 Cambridge study measured EdgeWise at 75% recall and 62% precision on cylinders [6]. It is old, so milestone 0 matters more.

**Stage A status (2026-12-27): built and tested, up for review.** After milestone 5, the engine is extended in stages: A, the building itself, export per category, analysis inside the limit box, saved projects; B, connected ducts and pipes with fittings, then hangers, unistrut, cable tray and conduit; C, light fixtures, parking spaces, stairs, railings, equipment and beams.

Generated office floors with slanted walls, glass, niches, furniture and mirrors. 9 of them were made after the last change, 24 were used while tuning:

| | Found, 9 new floors | Correct results | Found, 24 floors | Correct results |
|---|---|---|---|---|
| Walls (length) | 99.8% of 1,639 m | 99.1% | 99.6% of 4,393 m | 99.2% |
| Doors | 94.0% of 84 | 95.3% | 95.6% of 226 | 97.3% |
| Windows | 92.0% of 125 | 96.2% | 94.7% of 374 | 97.7% |
| Columns | 100% of 25 | 96.2% | 98.8% of 84 | 98.8% |
| Floors (area) | 98.9% of 3,535 m2 | 96.3% | 99.4% of 10,035 m2 | 96.8% |
| Ceilings (area) | 98.3% of 3,361 m2 | 98.8% | 98.2% of 9,576 m2 | 98.8% |

Widths and heights of doors and windows on the new floors are typically within 14 mm; 95% are within 65 mm for doors and 27 mm for windows. A real building is harder.

- **Project scan, `fit building`:** 53 s for 378 walls (2,602 m), 180 columns, 9 floors, 142 ceilings, 48 windows and 85 doors or wide openings. There is no known answer to compare with. By eye, the model lies on the scan, and the long outside wall has its rows of windows and its loading doors.
- **Points with a category there:** floors 27.0%, walls 20.5%, ceilings 14.7%, columns 1.5%, ducts 1.2%, pipes 1.0%, windows 0.7%, doors 0.5%. 32.8% have none yet: furniture, equipment, hangers, lights, the outside and everything of stages B and C.
- **Whole analysis, `fit all`:** 4 min 19 s, 3.0 GB of memory, 2,210 elements.
- **Export of the whole project scan:** 2 min 14 s, 0.02 GB of memory. The points in the files add up to all 637,743,444.
- **Known gaps:** some ducts and pipes are modeled in pieces, or missed after an offset, although the scan shows them (stage B). Trees outside still give a few pipes. Capitals of columns have no category. A closed part of a wall next to an opening can be taken for a part of the opening.

## 9. AI evidence for v2

IoU is an overlap score, where 100 is perfect. These are the best results on Industrial3D, a benchmark of water-treatment plants [7]. Expect different numbers on healthcare and commercial buildings.

| Class | IoU | Class | IoU |
|---|---|---|---|
| I-beam | 98.5 | Valve | 47.3 |
| Rectangular beam | 95.0 | Elbow | 43.2 |
| Duct | 91.1 | Reducer | 21.1 |
| Pipe | 78.3 | Tee | 3.2 |

- **Cable tray:** one MEP study reports true-positive rates above 97% for pipe, duct and tray, but only 69.1% average IoU across all classes [8].
- **Unistrut:** I found no public dataset that labels it. At 1 5/8", it is about two voxels wide at 2 cm, so it needs 5 mm data or finer.
- **Labels are the main cost.** Industrial3D needed 612.7 million labeled points and still scored poorly on rare classes [7]. Synthetic scans made from Revit models you have the right to use could add to real labels, not replace them.

**Model options**
- **Utonia** (pretrained Point Transformer V3): code is Apache-2.0, but the weights are CC-BY-NC 4.0, which is non-commercial [9]. Do not use them for anything commercial.
- **PointTransformerX:** no custom CUDA operators, and it exports to ONNX [10]. I could not confirm a code release or license.
- **Runtime:** train in PyTorch and run inference as a separate process that writes labels per tile. Vulkan does not help here.

## 10. Test data, risks and open questions

**Test data**

Use only scans marked "Cleared". Record each one in `testdata/SOURCES.md` with owner, terms and date checked.

| Scan | Good for | Status |
|---|---|---|
| Generated E57 files | Unit tests, memory and restart tests at 25 GB | Cleared |
| NavVis MLX sample, mechanical room, E57 [12] | Milestones 0 and 3 to 5 | Free download; check its terms first |
| Rohbau3D, construction-stage buildings, terrestrial [13] | Multi-scan data, structure | CC BY 4.0, credit the authors |
| Labelled indoor dataset for BIM [14] | Walls and floors, later AI tests | CC BY 4.0, credit the authors |
| Tay's existing sample cloud | To be decided | On hold until its owner and terms are known |
| Client-provided project scan | Real-world test from milestone 2 on | Cleared by Tay Othman, 2026-12-26; this PC only |

**Risks**
- EdgeWise may already be good enough. Milestone 0 tests this cheaply.
- Scans of occupied spaces can show private information. Keep them local and out of git.
- Unified or mobile scans may lack scan positions, which weakens normal direction and photo-based detection.

**Questions for Tay**
1. Which license should it have? Settled: the project belongs to Tay personally (2026-12-28). Without a license, all rights are reserved.
2. Which Revit versions must it support?
3. Is each test scan one unified cloud or separate scans?
4. Which scanner is typical, and do the E57 files include photos?
5. Should Revit pipes and ducts be native elements or DirectShapes by default?
6. Walls are planned for v2, after the gate in milestone 6. Ceilings are not planned as elements at all; only their height per level is measured. Should either come earlier?

## 11. Block for `CLAUDE.md`

```markdown
# PrimeScan rules
- Read docs/HANDOFF.md first. Work one milestone at a time and stop at each gate.
- Never load a whole cloud into memory. Stream it and keep peak RAM under 8 GB.
- Rust: no `unwrap()` in library code. Run `cargo fmt`, `cargo clippy` and `cargo test` before calling work done.
- All stored and internal units are meters. Convert only at the edges: the Revit importer (feet) and the viewer display (feet and inches by default, metric as an option).
- elements.json is the only link between the engine and the importers. Bump schema_version on any change.
- Never overwrite a measured size with a nominal one. Flag inferred geometry.
- Python importers: Python 3.9 compatible, start with `#! python3`, then `# -*- coding: utf-8 -*-`, then `# Author: Tay Othman`.
- Revit code uses the standard Revit API only. Do not import pyRevit.
- The Revit importer runs through the MCP server of pyRevit. Do not use Rhino.Inside.Revit.
- Only use scans marked Cleared in testdata/SOURCES.md. If a scan is not listed, stop and ask.
- Never commit scan files or client data, and never name a client or project in code, tests, logs or commits.
- Do not open or extract photos embedded in an E57 unless that scan is cleared.
- Tests use generated E57 files.
- Prefer small, targeted changes over rewrites.
```

## 12. First prompt for Claude Code

```text
Read docs/HANDOFF.md and CLAUDE.md. Do not write code yet.
1. List anything in the handoff that is unclear, wrong or risky.
2. Ask me the open questions in section 10 that block milestone 1.
3. Propose the milestone 1 plan: files, types, tile format, CLI arguments and tests,
   including a generator for synthetic multi-scan and single-scan E57 files.
Wait for my approval, then build milestone 1 only.
```

## Sources

1. ClearEdge3D EdgeWise: https://www.clearedge3d.com/products/edgewise/
2. Scan-to-BIM price list, third party, 5 Nov 2026: https://aibimtool.com/blog/scan-to-bim-software
3. Revit 2027 and .NET 10: https://blog.autodesk.io/revit-2027-sdk-net-10-api-changes-and-additions/
4. Revit API, Create Pipes and Ducts: https://help.autodesk.com/cloudhelp/2018/CHT/Revit-API/files/GUID-0B91BAE8-59FD-4D4B-84E6-53B6A21DE00A.htm
5. Revit API, DirectShape: https://help.autodesk.com/cloudhelp/2016/ENU/Revit-API/files/GUID-DF7B9D4A-5A8A-4E39-8721-B7782CBD7730.htm
6. EdgeWise evaluation, Cambridge, 2018: https://www.repository.cam.ac.uk/bitstream/1810/279173/1/EG-ICE2018_012_final_v4.pdf
7. Industrial3D benchmark: https://arxiv.org/html/2603.28660v2
8. MEP segmentation study (abstract read only): https://www.sciencedirect.com/science/article/abs/pii/S0926580525004959
9. Utonia: https://github.com/pointcept/utonia
10. PointTransformerX: https://arxiv.org/html/2604.24169v1
11. `e57` crate: https://docs.rs/crate/e57/latest
12. NavVis MLX sample, mechanical room: https://www.navvis.com/resources/specifications/navvis-mlx-sample-data-mep
13. Rohbau3D, described in: https://arxiv.org/pdf/2611.06180
14. Labelled indoor point cloud dataset: https://www.mdpi.com/2306-5729/8/6/101

The Revit API links are for older versions. Check signatures against the installed SDK. Benchmarks in section 4 are my own.

## Stage B: details under the ceiling, and the AI review (2026-12-27)

Built:
- Search: elbows and joined ends, floors as one solid, column caps as parts of the column, lights, light supports, hangers, unistrut, ladder trays, conduit.
- AI review (`s2p-ai`): `s2p review --work W [--with claude|codex] [--box ..] [--plan] [--again] [--undo]`, `s2p ai [--ask]`. Goes area by area, several at once. Finished areas are kept in `reviewed.json`, so a review goes on where it ended. A new search forgets them. Pictures, sections and measurements are sent, not the scan itself.
- Viewer: switch for all point clouds, "AI review" panel (off by default), question before anything is sent (per project), live log with the words of each area, outlines of the areas, setup wizard, undo.
- New types: equipment, air_terminal, sprinkler, railing. `review` in an element says who changed it, what it was before and why. The schema is 0.1.5 (0.1.4 at the end of stage A).

Fair test: four generated floors (seeds 301 to 304) that were not used for tuning, the review run once. Found / right, in % of length:

| Type | Length | Search | With Claude | With Codex |
|---|---|---|---|---|
| Pipes | 145 m | 63.4 / 97.9 | 97.5 / 99.4 | 85.0 / 99.3 |
| Ducts | 66 m | 97.5 / 98.2 | 100 / 100 | 100 / 99.9 |
| Columns | 32 m | 100 / 100 | 100 / 100 | 100 / 100 |
| Cable tray | 25 m | 95.9 / 48.0 | 100 / 100 | 100 / 49.7 |
| Conduit | 202 m | 84.5 / 73.2 | 98.3 / 100 | 98.3 / 91.6 |
| Unistrut | 22 m | 86.0 / 89.1 | 89.3 / 92.7 | 93.4 / 96.3 |
| Lights | 50 m | 95.0 / 90.8 | 93.5 / 98.8 | 99.9 / 99.4 |
| Hangers | 131 m | 77.3 / 94.5 | 93.3 / 96.5 | 83.2 / 96.2 |
| Light supports | 41 m | 87.1 / 98.5 | 96.9 / 98.6 | 97.0 / 98.1 |
| Equipment | 24 m | not searched | 99.1 / 100 | 96.2 / 95.5 |
| Railings | 27 m | not searched | 100 / 100 | 100 / 100 |

- Ten areas. Claude read 3.6 million tokens (most of them from its cache) and wrote 95 thousand; Codex read 4.7 million and wrote 22 thousand. Both ran at the same time and took 4 min 41 s together.
- The one number that fell, lights found with Claude, came from lights that it added as upright boxes. `add_object` lays them along their length since then.
- What the test showed was used for tuning afterwards, so the next fair test needs new seeds.

Search alone on 20 other floors (seeds 100 to 119, used for tuning), before and after the work on mixed rows, hidden lower ends and standard sizes:

| Type | Before | Now |
|---|---|---|
| Pipes | 90.8 / 57.9 | 95.9 / 92.1 |
| Conduit | 57.7 / 87.0 | 93.2 / 98.2 |
| Unistrut | 82.0 / 98.0 | 90.4 / 98.2 |
| Lights | 81.0 / 82.3 | 92.2 / 96.0 |
| Hangers | 81.0 / 86.3 | 89.3 / 93.3 |
| Light supports | 79.5 / 95.4 | 90.6 / 96.7 |
| Ducts | 96.5 / 98.3 | 96.5 / 98.3 |
| Cable tray | 90.3 / 94.0 | 90.3 / 94.0 |

What makes the difference:
- Conduits in a row are taken from the arcs in the section. Equal spacing is only assumed where arcs explain less than half of the points.
- Where less than half of a circle shows, all parts of a line are fitted together. A part alone gave 38 mm for conduit of 56 mm.
- What shares a rack is mostly the same: conduit or pipe is decided for the rack, and also for pipes that the earlier search had found there. The generated floors have no pipes on such racks, so this needs a look on real scans.
- Thin-walled conduit has outside diameters of its own (17.9, 23.4, 29.5, 38.4, 44.2, 55.8 mm). A measured size this close counts as a hint, never as a size.
- A tray takes the direction of its rails and cables, and its size from its rails. One rail in the scan is enough for the height and for its own side.

After the fair test the search was tuned on its four floors as well. On them, without a review: pipes 90.3 / 99.5, conduit 84.5 / 87.7, cable tray 95.9 / 100, unistrut 86.0 / 94.8, lights 95.0 / 95.0; the others did not change.

Rooms with beams (pipe rooms 400 to 429, duct rooms 700 to 729), which showed what the 20 floors could not:
- Undersides of beams were read as rows of conduit, about 500 m of them. Stripes that the scan lines leave on a plate looked like gaps. A row now has to go up between its middles or be empty there.
- Trays without a visible hanger were refused, and their cables listed as conduit. Clear rungs over head height are enough now, with less confidence. In the pipe rooms 76.9 % of the trays are found and 87.7 % right, in the duct rooms 57.8 and 57.4 %.
- The lower edge of a beam was read as a hanging light. On a scan with ten or more lamps that are on, one that does not glow now needs more evidence. Double channels are no longer taken for lights.
- Results that are right in these rooms: conduit rose from 39.0 to 56.2 % (pipe rooms) and from 10.9 to 29.0 % (duct rooms); pipes are at 68.4 and 78.3 %, against 98.7 and 96.6 % in stage A, which did not look for thin ones. Most of the wrong pipes in the pipe rooms (975 m of about 1,060 m) are in the right place: they have the sizes of steel pipe, and the generator calls them conduit.
- `beams_and_cables_are_not_taken_for_something_else` keeps ten of these rooms as a test.

The project scan (637,743,444 points), search only, no review:
- 9,693 elements: 2,610 pipes and fittings (6,783 m), 2,407 conduits (6,850 m), 597 ducts (1,324 m), 503 channels, 556 lights, 1,819 hangers, 365 light supports, 6 trays, 378 walls, 180 columns, 85 doors, 48 windows, 48 ceilings, 4 floors, 84 bollards and 3 mullions. 3,157 of them are marked to check, mostly pipes, hangers and conduit.
- `fit all` takes 6 min 16 s with at most 4.4 GB of memory (stage A: 4 min 19 s and 3.0 GB).
- Rhino takes them in in 6 s, and all are closed solids.
- Checked by eye in two busy places only. Lights, large pipes with their bends, ducts, conduit and channels fit well there. Dark pipes and some short offsets were missed.

Limits:
- All percentages above come from generated floors. How right the types are on a real scan has not been measured, since no real scan with known answers is at hand.
- The search alone does not look for equipment and railings. They need the review until stage C.
- Hangers are the weakest type of the search: the short rods between a pipe and the slab are often hidden. With the rods of suspended fan units, which the generated floors got later, the 20 floors give 85.4 / 95.4 (table above: 89.3 / 93.3 without them).
- A review costs 0.3 to 0.5 million tokens for each area, most of them read from the cache.

## Viewer: tape measure and 3D mouse (2026-12-27)

Tape measure (`s2p-view/src/tape.rs`, `src/app/measure.rs`):
- The picture gives the rough place. The scan points around it are then read from the tiles: the one closest to the line of sight counts, moved onto the flat surface it is on, because one point alone is off by 2 to 3 mm. At edges and on thin pipes it stays as it is. On a fitted element, the surface of the element counts.
- Clearance looks at all points in a column 10 cm wide, also hidden ones. One or two points alone are stray. The lower side is the middle of the points if it is flat, and close to the lowest of them if it is round. Things up to 30 cm over the floor are skipped, and beside a wall or a cabinet it asks for another place.
- If the floor under something overhead was not scanned, the height of the fitted floor there, or else of the level, is used. The line is dashed then and the list says so.
- Without the scan (a project saved without it), the fitted elements are used instead.
- X and Y are the axes of the scan. They do not follow a building that stands at an angle.
- On a generated building, heights are within 3 mm. On the project scan, at 718 random places on fitted floors: 8 ms for an answer (48 ms at most). 345 have a height, 346 have nothing over them (nearly all on the roof), and at 27 something stands. Where a fitted element is within 5 cm of what the scan shows overhead (121 places), the middle difference is 1.4 mm. Measuring down again from what was found gives the same within 1 cm at 318 of 342 places; 92 of the 342 have no scanned floor, and of the others one is off by more than 5 cm.

3D mouse (`s2p-view/src/spacemouse.rs`, `src/app/cap.rs`):
- Reads the reports of the device through Windows (raw input), so no files of the maker are needed. The format of the reports and the directions follow what Blender does with the same devices; no code was taken.
- The driver turns the mouse wheel for programs it does not know. The viewer ignores the wheel while the cap is held, or everything would move twice.
- The horizon stays level, and parallel views do not turn. Buttons: Fit, and on larger models Top, Front, Right and ISO.
- Tested with played reports only. Windows reports the receiver on this PC as connected. How it feels, and whether every direction is as expected, has to be tried by hand.

## Stage C: parking, stairs, railings, equipment, beams, sprinklers (2026-12-27)

`s2p fit beams` and `s2p fit fitout` are new, and `fit all` runs both. The schema is 0.1.6. New are beams, parking spaces, stairs with landings, railings, equipment with furniture, sprinklers and vehicles.

How it decides:
- **Beams:** concrete ones by their three sides under a slab. Steel ones by web and flange; at least half of the web has to be seen, and conduits stacked over each other are no web.
- **Parking spaces:** two painted lines of the same paint, with a usual width. Hatched areas are no spaces, and nothing may be built on them.
- **Cars:** size and outline of a car, with the points around the outside. A box full of points is something else.
- **Stairs:** a row of steps of even rise and run. A flight has to start on a floor, a landing or level ground.
- **Short pipes:** a stub under 1 m seen on less than 150 degrees only counts if a pipe connects to it. Short channels had passed as 2 inch pipe.
- **Railings:** level or sloped rails with posts, or two or more rails over each other. Pipes that turn out to be rails are moved over.
- **Sprinklers:** upright, pendent and recessed heads on a pipe or in a ceiling, with free space around them.
- **Equipment:** what stands on the floor or hangs from the wall and is nothing else. `kind` says which sort: machine, cabinet, tank, rack, fan unit, box. A box on a wall is an `electrical panel` or a `pull box` only if a conduit ends there. Otherwise it is a `wall box`, because screens, dispensers and signs have the same shape.
- **Ceilings** have to be smooth. Clipped hedges outside had been taken for some.

Generated floors, searched on the graphics card and on the processor. Found / right, in %:

| 20 floors with services | Amount | Card | Processor |
|---|---|---|---|
| Pipes | 475 m | 95.8 / 92.1 | 95.8 / 92.1 |
| Ducts | 318 m | 96.5 / 97.9 | 96.5 / 97.9 |
| Columns | 160 m | 100 / 100 | 100 / 100 |
| Cable tray | 88 m | 90.3 / 94.6 | 95.2 / 100 |
| Conduit | 946 m | 93.3 / 98.9 | 88.2 / 92.2 |
| Unistrut | 78 m | 93.0 / 99.5 | 90.3 / 98.7 |
| Lights | 345 m | 95.2 / 97.3 | 92.6 / 96.0 |
| Hangers | 631 m | 86.8 / 95.2 | 86.1 / 95.8 |
| Light supports | 300 m | 91.5 / 96.7 | 90.6 / 96.3 |
| Railings | 133 m | 99.1 / 100 | 99.1 / 100 |

| 12 halls | Amount | Card | Processor |
|---|---|---|---|
| Beams | 427 m | 100 / 100 | 100 / 100 |
| Parking spaces | 60 | 90.0 / 100 | 90.0 / 100 |
| Stairs | 67 | 83.6 / 95.0 | 83.6 / 95.0 |
| Vehicles | 21 | 95.2 / 100 | 95.2 / 100 |
| Sprinklers | 67 | 79.1 / 100 | 77.6 / 100 |
| Equipment | 106 | 91.5 / 98.0 | 91.5 / 98.0 |
| Furniture | 12 | 50.0 / 100 | 50.0 / 100 |
| Railings | 387 m | 55.0 / 93.9 | 55.3 / 93.9 |
| Pipes | 444 m | 98.2 / 94.9 | 98.0 / 90.9 |
| Conduit | 172 m | 83.4 / 100 | 69.8 / 100 |
| Hangers | 82 m | 71.7 / 85.5 | 72.5 / 85.1 |

`tests/services.rs` and `tests/halls.rs` check smaller sets on every test run. These floors were used while tuning, so expect less on others. To repeat: `cargo test --release -p s2p-core --test halls survey -- --ignored --nocapture`, and the same with `--test services`.

- The survey of the 20 floors has a limit of 93 % for conduit that is right. The processor misses it with 92.2 %: one row of four conduits is read differently. The card is the normal way, so this was left.
- On the project scan, by eye on samples: cars and stairs were all plausible, upright sprinklers mostly right. One steel beam is a bundle of conduits. Some slats of a fence count as rails. One real steel beam on the outside is missed, as only a third of its web was scanned.

## Stage D: searching on the graphics card (2026-12-27)

The heavy searches run as compute shaders through `wgpu` (`s2p-core/src/gpu`): the flat pieces that make ducts, walls and slabs, round pieces that make pipes, and thin strands that make conduit and rods. The processor reads files, joins the results and writes. No NVIDIA software is needed; it uses DirectX 12 or Vulkan.

- **A card that suits:** any real card with 512 MB buffers. Without one, or if it gives up on the way, the processor takes over with the same search.
- **Switching it off:** `--no-gpu`, "Search on the graphics card" in the viewer, or the variable `S2P_GPU=off`. `S2P_GPU=check` turns on the checks of memory bounds, to look for mistakes in the shaders.
- **Repeatable:** the same scan gives the same elements to the last digit, with any number of threads and over an earlier result. `fit all` and "Analyze" forget earlier results first, so they cannot steer the new search. `tests/card.rs` checks this, and that card and processor agree.
- **Memory:** `mimalloc` replaces the memory manager of Windows, which made threads wait for each other. Points are held in a compact form while searching.

`fit all` on the project scan (29,068 tiles, all types), on an A40 with 32 threads:

| | Card | Processor only |
|---|---|---|
| Time | 3 min 22 s | 6 min 20 s |
| Processor time, all threads | 1,920 s | 9,340 s |
| Most memory | 5.4 GB | 5.0 GB |

- Before this stage it took 9 min 50 s and 7.3 GB. Three runs on the card gave the same file.
- 10,609 elements come out on the card and 11,014 on the processor. The numbers of walls, floors, doors, windows, parking spaces, stairs and cars are the same; those of small things under the ceilings differ.
- The processor still unpacks tiles, measures runs on all points and joins results.

## Every object is a solid (2026-12-27)

No meshes are written any more. `model.sat` (ACIS 4.0 text, which newer versions read) holds every element as an exact body: cylinders, bent elbows as tori, boxes and slabs with holes (`s2p-core/src/solid.rs`, `sat.rs`). Rhino and Revit importers build the same solids themselves from `elements.json`.

- SAT has no layers and no names, so each type has its color.
- Rhino 8 and 9 write SAT but do not read it. Use the importer there.
- Reading the file in Revit 2026 is prepared in `importers/tests/run_in_revit.py`, but has not been tried yet.

## Other point cloud formats (2026-12-27)

`s2p ingest`, `s2p info` and the viewer read these besides E57 (`s2p-core/src/clouds`). Everything after the tiles is the same for all.

| Format | What is read |
|---|---|
| LAS 1.0 to 1.4, LAZ | Point formats 0 to 10, color, intensity, units from the coordinate system. Points marked as deleted are left out |
| PTX | All scans of a file, with where the scanner stood. `0 0 0` is a shot that did not come back |
| PTS | Position, intensity, color |
| PLY | Text and both binary forms. Faces are ignored |
| PCD | Text, binary and compressed. A viewpoint counts as the place of the scanner |
| XYZ, TXT, CSV, ASC | Finds out which column is what, from names or from the numbers. Decimal commas work |

- **Units:** PTX is in meters, and LAS often says its units. The others do not. `--units m|ft|usft|in|cm|mm` sets them; without it, meters are used, with a warning. The viewer asks. A US survey foot is not the same as a foot: far from the origin of a state plane system, the difference can be more than a meter.
- **Intensity and color** have no fixed scale in these formats. Points from all over the file show which one it is.
- **ReCap (RCP, RCS)** cannot be read: only Autodesk's own programs can. Export E57 or PTS from ReCap Pro. The tool says so when such a file is chosen.
- **Scanner positions** are only in E57 and PTX. A generated floor was read once as E57 and once as PLY, without the positions and in feet: both gave the same shares found and right.
- **Speed**, 300 million generated points in one scan, file cached in memory: LAS 9 s, LAZ 11 s, PTS 13 s, with at most 0.8 GB of memory. Each scan is read by all threads at once.
- **Damage:** a file that ends too early is refused with both numbers of points. Only E57 has checksums.
- `s2p save --scan` keeps the scan in its own format. `s2p export` always writes E57.
- `tests/formats.rs` writes every format and checks place, color and intensity of each point. Files from real programs have not been tried yet, as none are at hand.

## Several files in one project (2026-12-27)

`s2p ingest` and `s2p info` take several files, folders or patterns such as `scans/*.e57`, and "Open scan..." lets you choose several with Ctrl or Shift. The formats can differ.

- **Alignment:** all files have to be registered to the same coordinates. Nothing is moved to fit. Files more than 5 km apart are refused, and so is the same scan twice.
- **Units:** `--units`, or the answer in the viewer, only counts for the files that do not say theirs.
- Scans are named after their file, such as `north wing: Station 004`, so each can be shown, hidden and colored on its own.
- A stopped run goes on where it was, as with one file. Saving a project with its scan needs all of the files.
- `manifest.json` lists them under `files`.

## The list of doubtful items (2026-12-27)

Everything the AI review or the search is not sure of comes into one list, which a person goes through. "Check items" in the viewer, or `s2p checks --work <folder> [--asked] [--most N]` to print it.

**What is on it** (`s2p-core/src/checks.rs`):
- Questions of the AI review. It has a tool `ask` for what it cannot settle: a question, its own best guess, and the types that come into question. These come first.
- Elements whose type or shape is less than 70 % sure, and elbows that no point shows. Joined pieces of one line are one item.
- If switched on, long things that the search found but could not name.

**The window** (`s2p-view/src/app/checks.rs`):
- Zooms to each item and hides the rest. Only the points are shown, with an outline of what is asked about, so the model does not cover the evidence.
- The view comes from where the item can be seen: up to 40 directions are tried on the points around it, and a wall that it is on has to be behind it (`s2p-view/src/sight.rs`). On the project scan, 45 of 53 items taken at even steps can be seen freely, found in 79 ms at most. The next item is prepared ahead.
- Confirm, change the type (one click for the likely ones), give a kind such as "sprinkler main", take it out, or undo. Keys: N next, B back, Enter confirm, Delete take out, Ctrl+Z undo.
- The list can be limited to a level, a type or the limit box, and sorted by place, length or how sure it is. What is left of a list can be confirmed as a whole.
- Any other element: click it, then "Correct...".

**What a person decides stays:** neither a new search nor a review changes or replaces it, and what was taken out does not come back (`removed.json`). "Undo review" keeps it, too. The points are sorted again when the window is closed. Measured sizes are never changed.

On the project scan the search alone leaves 3,199 items (10,609 elements), and 10,620 long things it could not name. That is far too much to go through by hand. A review is meant to shorten it, but how much has not been measured there.

## Detail from the AI: valves, flanges, equipment (2026-12-28)

Step 4 of `docs/PLAN_DETAIL.md`. Claude Code and Codex have a new tool, `add_detail` (`s2p-ai/src/tools.rs`). It only changes the detailed model; the plain element stays as it is.

- **They point, the tool measures** (`s2p-core/src/parts.rs`). With `valve` or `flange` they give a place on a pipe, with `bodies` a rough box for each solid of a machine. No size is ever taken from them. It is refused if the points do not show the part.
- **Valves:** two flanges with a body between them, or a body alone, then a handwheel or lever with its stem if one shows. A flange or a valve is added to its pipe (`replaces` is false). Roles: `flange`, `valve` or its kind such as `gate valve`, `handwheel`, `lever`, `stem`.
- **Equipment:** boxes, cylinders and upright cones, each fitted to its own points. They replace the plain box in the detailed model, and only if they explain at least 3 % more of the points within 20 mm.
- **What was not seen** is marked `inferred` and says why, such as a hidden body between two flanges.
- `brief` lists the places where a pipe is thicker, so that none is overlooked. These are hints, not findings.
- Valves stay at their place when pipes are joined, split or get another name. `undo_review` takes them back.
- `s2p synth --detailed` makes rooms with valves and loose flanges, and halls with machines, and lists them in the known answer. `s2p score` counts them: the middle within 50 mm, the diameter within 25 mm.
- Tests: `cargo test --release -p s2p-ai --test details`; with `-- --ignored` for the surveys. They point up to 2 cm beside the right place, without an AI.

**Measured on generated buildings that were not used for tuning:**

| | There | Found | Right |
|---|---|---|---|
| Pointed at without an AI, 12 rooms: flanges | 78 | 87 % | 94 % |
| The same: valves | 35 | 91 % | 91 % |
| The same: wheels and levers | 33 | 61 % | 85 % |
| Codex, 3 rooms: flanges | 23 | 20 | 20 of 20 |
| Codex, 3 rooms: valves | 8 | 8 | 9 of 9 |
| Codex, 3 rooms: wheels and levers | 9 | 8 | 8 of 8 |

- Points on machines within 20 mm of their solids: 56 % with the plain box, 99.6 % with several solids (11 machines, without an AI). With Codex, two machines went from 79 % and 72 % to 100 %.
- "There" counts what a scanner could see. Right ones can also be among those that hardly show, so there can be more of them.
- In a first run, Codex left out valves whose handle is hidden. The rules now say to add them and to ask. A second run on the same room found 5 of 5 instead of 2.
- The review as a whole beats the search, but not for each type: in one room, right ducts fell from 43 % to 37 %, and right pipes from 50 % to 48 % in another.
- A room or hall takes Codex 2 to 4 minutes and 1.2 to 2.4 million tokens read.
- **Not done:** no run with Claude Code. It answered that its subscription cannot be used. Nothing was tried on a real scan or in Revit. The wheels, levers and machines are those of the generator, which are simpler than real ones.
- One reviewed room and one hall were imported into Rhino 9.4, plain and detailed: 431 solids, all closed, none failed.

## Real scan and Revit (2026-12-28)

Step 5 of `docs/PLAN_DETAIL.md`: one area of the project scan, 15 x 15 m on level 2, with 436 elements. Everything ran on this PC, without an AI review.

**Revit 2026, through the MCP server of pyRevit:**
- The first import failed, before it changed anything: the Python of Revit does not fill a .NET list from a Python list. `net_list` in `s2p_revit.py` does it item by item.
- Clean and detailed came in as shapes with 436 of 436 elements, in under 3 s each. The detailed import replaced the clean one. Place and size are off by less than 0.0001 mm, and the 26 detailed elements have the volume of the file.
- As Revit pipes and ducts, 436 of 436 as well, tried in a temporary project only: 84 pipes and 7 ducts are native. The nearest standard size is up to 1.9 mm off. Revit warns that it cannot calculate the flow in them.
- `run_in_revit.py none WORK` tests without a template, and now also the detailed model. Its check of round shapes compares radii, since Revit only estimates their volume.

**Details in this area:** 22 channels, 4 doors. The open side of 14 of 23 channel profiles is inferred.

**Valves and flanges on real points:** each of the first 40 places where `brief` says that a pipe is thicker was tried as a valve, then as a flange, without anybody looking.
- At first 31 were taken as valves, 29 of them with a lever. Most were too short, far too wide, or had a "lever" that nothing held. `parts.rs` now has limits for these, and 17 valves and 8 flanges are left. How many of them are right is not known.
- So the tool does not protect against a wrong name on a real scan. The AI review, or a person, has to see that it is a valve.
- The generated rooms kept their scores: flanges 88 % found and 96 % right, valves 89 % and 91 %, handles 64 % and 92 %.

**Open:** no AI review of a real scan yet. Claude Code answers that its subscription cannot be used. Tay decided that Codex is not used for this project. The scan is cleared for this PC only, so sending an area of it to Claude needs a clear yes from Tay first.

## Updating Revit from the viewer (2026-12-28)

Tay accepted Gate B and asked for a workset of its own and for updates instead of new elements. Both are built, see the Revit importer in this document.

- The same area in a temporary project with worksets: clean 436 new; then detailed 28 updated and 408 unchanged, all with the same Revit ids; without walls 8 removed and 428 unchanged; with walls again 8 new. Each took under 2 s, and all of it was on `PrimeScans`.
- **Not tried yet:** the button of the viewer with a real Revit project. The parts are tested on their own: the dialog and its words with a stand-in for Python, and the import in Revit in temporary projects. More than one user in a central model was not tried either.
