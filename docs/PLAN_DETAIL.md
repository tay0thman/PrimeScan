# Milestone plan: Clean and Detailed solids

Author: Tay Othman. Date: 2026-12-28. Status: **approved 2026-12-28. Steps 0 to 5 are done, and Gate B is accepted. The AI review of a real area is still missing, see the handoff.**

## Goal

One analysis gives two models, chosen on import:

- **Clean** is what PrimeScan makes today: simple solids, straight runs, tidy joints.
- **Detailed** replaces or adds to those solids with real profiles and parts.

The scan sets position and size. The AI review says what a part is. A catalog fills in only what the scan cannot show, and that is always marked.

## What each type gets

The counts are from the analysis of the cleared project scan (search only, 10,609 elements).

| Type | Count there | Clean, as today | Detailed | Who decides |
|---|---|---|---|---|
| Unistrut | 401 | Bar | C-shaped channel, open side found from the scan or marked as inferred | Search |
| Doors | 70, and 15 wide openings | Box cut out of the wall | Frame and leaf, the leaf only if it was scanned | Search |
| Windows | 48 | Box cut out of the wall | Frame, bars and pane | Search |
| Cable tray | 6 | Box | Two rails and rungs, or a trough if it is solid | Search, kind from the AI |
| Pipe valves and flanges | Not found today | Nothing | Flange disks, valve body, handwheel or lever | AI, measured on the points |
| Equipment | 379 | Mostly one box | Several measured boxes, cylinders and tapers | AI, measured on the points |
| Steel beams | 1 | Web and flanges | The same | Done already |

Not in this milestone: slots in channels, bolts, threads, clevis hangers, light housings, and duct seams. Slots would add thousands of faces and tell nothing about the building. Clevis hangers are the likely next type, since there are 1,620 rods.

## How it is stored

`elements.json` goes to schema 0.1.8. `shape` and `parts` do not change, so Clean stays exactly as it is. Each element can have a new list:

```json
"detail": {
  "replaces": true,
  "bodies": [
    { "role": "channel", "basis": "catalog", "source": "strut 41 x 41 mm", "shape": { "type": "profile" } }
  ]
}
```

- `replaces` says whether the bodies stand in for the clean solid (channel) or are added to it (valve on a pipe).
- `basis` is `measured`, `catalog` or `inferred`, for each body. A measured size is never replaced by a catalog size: if they differ, both are kept.
- `profile` is the only new shape: a flat outline, pushed along a line in any direction. Today's `slab` can only lie level.
- **Why not use `parts`:** the engine uses `parts` to sort scan points and to score results. Catalog geometry there would claim points that it does not explain.

## Steps

Each step ends with formatting, clippy and all tests, and is committed on its own.

### 0. Safety net
- Start a git repository. Its data goes to `X:`, outside the synced folder, so that the sync cannot damage it.
- Extend `.gitignore` first: it covers E57, but not LAS, LAZ, PLY, PTS, PTX, PCD or text scans, nor saved projects.
- Nothing is pushed anywhere.

### 1. Fix the unistrut test
- The card finds 93.3% and the limit is 94%; the processor finds 98.3%. All four misses are 24 to 42 cm long.
- Find where the card loses them, and correct it there. The limit is not lowered.
- **Done when** the test passes on the card and on the processor, and no other type gets worse.

### 2. The format, all the way through
- Schema 0.1.8, `profile`, and `detail` in `elements.rs`, `solid.rs`, `sat.rs` and `mesh.rs` (drawing only).
- Both importers ask "Clean or Detailed". The viewer and `s2p save` get the same switch. Clean is the default.
- An element without detail comes in clean, also in a Detailed import, and the report counts these.
- **Done when** a hand-written file with every kind of body gives closed solids in Rhino and in the SAT file, and a Clean import equals today's.

### 3. Detail from the search: channels, doors, windows, trays
- New command `s2p fit detail`, also run at the end of `fit all`. It can be repeated without searching again.
- Any new pass over all points runs on the graphics card, with the processor as fallback.
- **Done when** the pass marks below are met on new generated floors.

**Gate A: stop. Tay looks at the result in Rhino.**

### 4. Detail from the AI: valves, flanges, equipment
- New tool `add_detail` for Claude Code and Codex. They point at a place, name the part and pick a template. The tool measures it and refuses it if the points do not fit.
- They never give a size as a number. What they cannot settle goes on the list of doubtful items, as now.
- Generated rooms already contain valves and flanges; the known answers have to list them too.
- **Done when** the review beats the search alone on new generated rooms, for each type.

### 5. Real scan and Revit
- Try Detailed on one area of the cleared project scan.
- Run the Revit importer through the MCP server of pyRevit, which has not been recorded as done yet. Tay switches the server on.
- **Before any AI review of the project scan, ask Tay:** pictures and measurements of it would go to Anthropic or OpenAI.

**Gate B: stop. Review, then update the handoff.**

## Pass marks (proposed)

On generated floors that were not used for tuning:

| | Target |
|---|---|
| Bodies that are closed solids | 100% |
| Clean model compared with today | Identical, except for the unistrut fix |
| Open side of channels right, where the scan shows it | at least 90% |
| Frames of doors and windows, size | 95% within 25 mm |
| Valves and flanges, with the AI | at least 80% found, 90% right |
| Points of equipment within 20 mm of its solids | clearly more than with one box |
| Bodies without `basis` | none |
| Time added to `fit all` on the project scan | at most 30 s, without the AI |
| Memory | below 8 GB |

## Risks

- **Small parts may not be in the scan.** The lips of a channel are a few millimeters thick, close to the noise. The open side will often be inferred.
- **Revit can get slow** with many small solids. Detailed can therefore be limited to chosen types or a limit box.
- **Generated scans are easier than real ones.** Without a real area modeled by hand, accuracy on real scans stays a judgment by eye.
- **AI cost:** a review already takes 0.3 to 0.5 million tokens for each area, and detail adds to that. It stays off by default.
