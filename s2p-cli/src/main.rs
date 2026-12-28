//! `s2p`: command line for the PrimeScan engine.
//!
//! Output never includes scan or file names, because those often name a client.

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand, ValueEnum};
use s2p_ai::program as ai;
use s2p_ai::review::{areas, review, Options as Review};
use s2p_ai::server::ServerArgs;
use s2p_core::beams::fit_beams;
use s2p_core::building::{fit_building, Building};
use s2p_core::checks::{self, checks};
use s2p_core::clouds::{self, kind_of, Unit, ENDINGS};
use s2p_core::detail::{detail, Details};
use s2p_core::ducts::{fit_ducts, Ducts, MIN_SIZE_M};
use s2p_core::edit::{forget_finished, load_both, undo_review};
use s2p_core::elements::{Element, ElementsFile, Shape};
use s2p_core::export::{export, ExportOptions};
use s2p_core::fitout::{fit_fitout, Fitout};
use s2p_core::gpu;
use s2p_core::hung::{fit_hung, Hung};
use s2p_core::info::info;
use s2p_core::ingest::{check_crc, ingest_all, IngestOptions};
use s2p_core::items::ItemType;
use s2p_core::label::{label, DEFAULT_TOLERANCE_M};
use s2p_core::levels::{levels, Detected, Levels};
use s2p_core::look::open_to_look;
use s2p_core::manifest::Manifest;
use s2p_core::manifest::WorkFolder;
use s2p_core::parts::{score_parts, share_on};
use s2p_core::pipes::{fit_pipes, Pipes, MIN_OD_M};
use s2p_core::progress::{count, Progress};
use s2p_core::project::save_project;
use s2p_core::region::Region;
use s2p_core::score::{score, Score};
use s2p_core::score_types::{mistakes, score_types, table};
use s2p_core::synth::{synth, BuildingKind, SynthOptions, XyzStorage, NOISE_M};
use s2p_core::thin::thin;
use s2p_core::verify::verify;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{channel, RecvTimeoutError};
use std::time::{Duration, Instant};

#[derive(Parser)]
#[command(
    name = "s2p",
    version,
    about = "Laser scans to Rhino and Revit geometry"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Describe scan files without reading all their points or opening photos
    Info {
        /// Files, or a folder with them
        #[arg(required = true)]
        files: Vec<PathBuf>,
        /// Also check the whole file for damage (reads all of it)
        #[arg(long)]
        check_crc: bool,
    },
    /// Split one or several scan files into 4 m tiles; run again to continue
    /// after a stop. Reads E57, LAS, LAZ, PLY, PCD, PTS, PTX and points as text
    Ingest {
        /// Files of one building in the same coordinate system, or a folder
        /// with them
        #[arg(required = true)]
        files: Vec<PathBuf>,
        /// Units of the files that do not say them: m, ft, usft (US survey
        /// feet), in, cm or mm
        #[arg(long, value_parser = parse_unit)]
        units: Option<Unit>,
        /// Folder for the tiles; use a fast local disk that is not synced
        #[arg(long)]
        work: PathBuf,
        /// Memory to aim for, such as 6GB or 800MB
        #[arg(long, default_value = "6GB", value_parser = parse_bytes)]
        max_ram: u64,
        /// Worker threads; all processors by default
        #[arg(long)]
        threads: Option<usize>,
        /// Check the whole file for damage before starting
        #[arg(long)]
        check_crc: bool,
        /// Discard earlier progress in the work folder
        #[arg(long)]
        restart: bool,
    },
    /// Assign points to the elements they lie on, such as pipes and ducts
    Label {
        #[arg(long)]
        work: PathBuf,
        /// Elements to use, in the format of elements.json
        #[arg(long)]
        elements: PathBuf,
        /// How far a point may lie from a surface, in millimeters
        #[arg(long, default_value_t = DEFAULT_TOLERANCE_M * 1000.0)]
        tolerance_mm: f64,
        /// Memory to aim for, such as 6GB or 800MB
        #[arg(long, default_value = "6GB", value_parser = parse_bytes)]
        max_ram: u64,
        /// Worker threads; all processors by default
        #[arg(long)]
        threads: Option<usize>,
    },
    /// Make a thinned copy with one point per cubic centimeter
    Thin {
        #[arg(long)]
        work: PathBuf,
        /// Memory to aim for, such as 6GB or 800MB
        #[arg(long, default_value = "6GB", value_parser = parse_bytes)]
        max_ram: u64,
        /// Worker threads; all processors by default
        #[arg(long)]
        threads: Option<usize>,
    },
    /// Find the floors and write levels.json, which you can edit
    Levels {
        #[arg(long)]
        work: PathBuf,
        /// Discard changes made by hand and use the floors that were found
        #[arg(long)]
        reset: bool,
        /// Memory to aim for, such as 6GB or 800MB
        #[arg(long, default_value = "6GB", value_parser = parse_bytes)]
        max_ram: u64,
        /// Worker threads; all processors by default
        #[arg(long)]
        threads: Option<usize>,
    },
    /// Find building elements and write them to elements.json
    Fit {
        /// What to look for
        #[arg(value_enum)]
        what: What,
        #[arg(long)]
        work: PathBuf,
        /// Only look inside this box: x,y,z of its center, length, width and
        /// height in meters, and an angle in degrees if it is turned
        #[arg(long = "box", value_parser = parse_box, allow_hyphen_values = true)]
        within: Option<Region>,
        /// Memory to aim for, such as 6GB or 800MB
        #[arg(long, default_value = "6GB", value_parser = parse_bytes)]
        max_ram: u64,
        /// Worker threads; all processors by default
        #[arg(long)]
        threads: Option<usize>,
        /// Search on the processor only, not on the graphics card
        #[arg(long)]
        no_gpu: bool,
    },
    /// Write the points of each item type to an E57 file of its own
    Export {
        #[arg(long)]
        work: PathBuf,
        /// Folder for the E57 files
        #[arg(long)]
        out: PathBuf,
        /// Only these types, such as pipe,duct,cable_tray; all by default
        #[arg(long, value_delimiter = ',', value_parser = parse_type)]
        types: Vec<ItemType>,
        /// Only these levels, such as L2,L3; all by default
        #[arg(long, value_delimiter = ',')]
        levels: Vec<String>,
        /// A file per type and level instead of one per type
        #[arg(long)]
        by_level: bool,
        /// Replace files from an earlier export
        #[arg(long)]
        overwrite: bool,
        /// Worker threads; all processors by default
        #[arg(long)]
        threads: Option<usize>,
    },
    /// Save the elements and their geometry as a project folder of its own
    Save {
        #[arg(long)]
        work: PathBuf,
        /// New folder for the project
        #[arg(long)]
        out: PathBuf,
        /// Include the original scan files and the points, so that the project
        /// opens like the work folder. Files, or a folder with them
        #[arg(long, num_args = 1..)]
        scan: Vec<PathBuf>,
        /// Real profiles and parts in the geometry, where elements have a
        /// detail
        #[arg(long)]
        detailed: bool,
    },
    /// Compare what was found with a known answer in the same format
    Score {
        /// The elements.json to check
        found: PathBuf,
        /// The right answer, such as a .truth.json or an area modeled by hand
        truth: PathBuf,
        /// Also list what is wrong or missing
        #[arg(long)]
        list: bool,
        /// The work folder with the points, to check the solids of machines
        #[arg(long)]
        work: Option<PathBuf>,
    },
    /// Send Claude Code or Codex through the scan to correct and complete what
    /// was found. Pictures and measurements of the scan go to its maker
    /// through the account that is signed in there
    Review {
        #[arg(long)]
        work: PathBuf,
        /// Which program looks at it; it has to be installed and signed in
        #[arg(long = "with", value_enum, default_value_t = With::Claude)]
        with: With,
        /// Where the program is, if it is not found by itself
        #[arg(long)]
        program: Option<PathBuf>,
        /// The model that it uses; its own choice by default
        #[arg(long)]
        model: Option<String>,
        /// Only review this box, given like the one of fit
        #[arg(long = "box", value_parser = parse_box, allow_hyphen_values = true)]
        within: Option<Region>,
        /// Areas looked at at the same time
        #[arg(long, default_value_t = 4)]
        together: usize,
        /// Most calls for one area
        #[arg(long, default_value_t = 40)]
        calls: usize,
        /// Also look again at areas that were finished since the last search
        #[arg(long)]
        again: bool,
        /// Only tell how many areas there are, without sending anything
        #[arg(long)]
        plan: bool,
        /// Take back the changes of the last review
        #[arg(long)]
        undo: bool,
    },
    /// List what a person should look at: questions of the AI review, and what
    /// the search was not sure of. The viewer goes through the same list
    Checks {
        #[arg(long)]
        work: PathBuf,
        /// Only the questions of the AI review
        #[arg(long)]
        asked: bool,
        /// Most of them to print
        #[arg(long, default_value_t = 50)]
        most: usize,
    },
    /// Check whether Claude Code and Codex are installed and signed in
    Ai {
        /// Also ask each a short question
        #[arg(long)]
        ask: bool,
    },
    /// Let an AI program look at the scan and change elements: a server for the
    /// Model Context Protocol on standard input and output. Claude Code and
    /// Codex start it themselves
    Mcp(ServerArgs),
    /// Re-read all tiles and check that no point is missing or altered
    Verify {
        #[arg(long)]
        work: PathBuf,
    },
    /// Generate an E57 file of a made-up building, with its ground truth
    Synth {
        file: PathBuf,
        /// 1 for a unified cloud without a pose, more for separate posed scans
        #[arg(long, default_value_t = 3)]
        scans: u16,
        /// Total points, such as 500K, 10M or 1.9B
        #[arg(long, default_value = "10M", value_parser = parse_count)]
        points: u64,
        /// How coordinates are stored
        #[arg(long, value_enum, default_value_t = Xyz::Scaled)]
        xyz: Xyz,
        #[arg(long, default_value_t = 1)]
        seed: u64,
        /// Which building to make
        #[arg(long, value_enum, default_value_t = Kind::Standard)]
        building: Kind,
        /// Real channels, valves and machines, with their bodies in the answer
        #[arg(long)]
        detailed: bool,
        /// Scanner noise in millimeters
        #[arg(long, default_value_t = NOISE_M * 1000.0)]
        noise_mm: f64,

        /// Share of points without a usable position
        #[arg(long, default_value_t = 0.0)]
        invalid_pct: f64,
        /// Leave out color
        #[arg(long)]
        no_color: bool,
        /// Replace the file if it exists
        #[arg(long)]
        force: bool,
    },
}

#[derive(Clone, Copy, ValueEnum)]
enum With {
    Claude,
    Codex,
}

#[derive(Clone, Copy, ValueEnum)]
enum Kind {
    /// The same two stories every time
    Standard,
    /// A different building for every seed, with mezzanines, stairs and roofs
    Varied,
    /// A different mechanical room per seed, where objects hide each other
    Room,
    /// A different room per seed with ducts, bare and insulated
    Ducts,
    /// A different office floor per seed with walls, doors and windows
    Offices,
    /// A different floor per seed with ducts, pipes, conduit, cable tray and
    /// lights under a bare slab
    Services,
    /// A different hall per seed with beams, sprinklers, a stair, railings,
    /// machines and parking spaces
    Halls,
}

#[derive(Clone, Copy, ValueEnum)]
enum What {
    /// Ducts first, then everything round, the building with its beams, what
    /// hangs under the ceilings, and what stands on the floors. This tells
    /// them apart best
    All,
    /// Level rectangular ducts, 5 inches and up
    Ducts,
    /// Everything round, 2 inches and up: pipes, conduit, round ducts,
    /// bollards and mullions
    Pipes,
    /// Walls, windows, doors, columns, floors and ceilings
    Building,
    /// Beams under floors and ceilings. Do the building first
    Beams,
    /// Lights and their supports, hangers, unistrut, cable tray, and pipes
    /// and conduit under 2 inches. Do those above first
    Hung,
    /// Stairs, railings, equipment, vehicles, tables, parking spaces and
    /// sprinklers. Do all others first
    Fitout,
    /// Real profiles and parts of unistrut, doors, windows and cable trays, for
    /// a detailed model. Needs no search
    Detail,
}

#[derive(Clone, Copy, ValueEnum)]
enum Xyz {
    /// Integers in 0.1 mm steps
    Scaled,
    F32,
    F64,
}

/// With many threads, the one of Windows makes them wait for each other.
#[global_allocator]
static MEMORY: mimalloc::MiMalloc = mimalloc::MiMalloc;

fn main() -> Result<()> {
    match Cli::parse().command {
        Command::Info {
            files,
            check_crc: check,
        } => {
            let files = scans_in(&files)?;
            for file in &files {
                if files.len() > 1 {
                    println!("\n{}", file.display());
                }
                print_info(&info(file)?);
                if check {
                    check_crc(file)?;
                    println!("{}", match kind_of(file)? {
                    clouds::Kind::E57 => "No damage found",
                    _ => "Only E57 files have checksums, so this one cannot be checked for damage",
                });
                }
            }
            Ok(())
        }
        Command::Ingest {
            files,
            units,
            work,
            max_ram,
            threads,
            check_crc,
            restart,
        } => {
            let options = IngestOptions {
                check_crc,
                restart,
                unit: units,
                ..options(max_ram, threads)
            };

            let files = scans_in(&files)?;
            if files.len() > 1 {
                println!("{} files", count(files.len() as u64));
            }
            let started = Instant::now();
            let manifest = with_progress(|p| Ok(ingest_all(&files, &work, &options, p)?))?;
            print_result(&manifest);
            println!("Finished in {}", duration(started.elapsed()));
            Ok(())
        }
        Command::Label {
            work,
            elements,
            tolerance_mm,
            max_ram,
            threads,
        } => {
            let elements = ElementsFile::load(&elements)?;
            let options = options(max_ram, threads);

            let started = Instant::now();
            let tolerance = tolerance_mm / 1000.0;
            let m = with_progress(|p| Ok(label(&work, elements, tolerance, &options, p)?))?;
            let mut totals = BTreeMap::new();
            for (item, n) in m.tiles.iter().flat_map(|t| &t.items) {
                *totals.entry(*item).or_insert(0) += n;
            }
            for (item, n) in totals {
                println!("{:<13} {} points", item.label(), count(n));
            }
            println!("Finished in {}", duration(started.elapsed()));
            Ok(())
        }
        Command::Thin {
            work,
            max_ram,
            threads,
        } => {
            let started = Instant::now();
            let index = with_progress(|p| Ok(thin(&work, &options(max_ram, threads), p)?))?;
            println!("Thinned to {} points", count(index.points()));
            println!("Finished in {}", duration(started.elapsed()));
            Ok(())
        }
        Command::Levels {
            work,
            reset,
            max_ram,
            threads,
        } => {
            let started = Instant::now();
            let o = options(max_ram, threads);
            let result = with_progress(|p| {
                thin(&work, &o, p)?;
                Ok(levels(&work, &o, reset, p)?)
            })?;
            print_levels(&result);
            println!("Finished in {}", duration(started.elapsed()));
            Ok(())
        }
        Command::Review {
            work,
            with,
            program,
            model,
            within,
            together,
            calls,
            again,
            plan,
            undo,
        } => {
            if undo {
                with_progress(|p| Ok(undo_review(&work, &IngestOptions::default(), p)?))?;
                println!("The changes of the review are taken back");
                return Ok(());
            }
            let within = match within {
                Some(r) => {
                    let shift = WorkFolder::reading(&work)?.load_complete()?.origin_shift;
                    let center = [0, 1, 2].map(|i| r.center[i] - shift[i]);
                    Some(Region { center, ..r })
                }
                None => None,
            };
            if again {
                forget_finished(&work)?;
            }
            if plan {
                let all = areas(&work, within)?;
                for a in &all {
                    let (lo, hi) = a.region.bounds();
                    println!(
                        "{:<4} x {:6.1} to {:6.1}, y {:6.1} to {:6.1} {:>5} elements {:>5} to check {:>5} unclear",
                        a.level, lo[0], hi[0], lo[1], hi[1], a.elements, a.to_check, a.unclear
                    );
                }
                println!("{} areas", all.len());
                return Ok(());
            }
            let kind = match with {
                With::Claude => ai::Kind::Claude,
                With::Codex => ai::Kind::Codex,
            };
            let state = ai::check(kind, program.as_deref(), false);
            if let Some(t) = state.trouble {
                bail!("{}. See {}", t.text(kind), kind.page());
            }
            let program = state.program.context("the program is gone")?;
            let options = Review {
                program,
                model,
                region: within,
                together,
                calls,
                server: (std::env::current_exe()?, vec!["mcp".into()]),
            };
            let started = Instant::now();
            let done = with_progress(|p| Ok(review(&work, &options, p)?))?;
            println!("{}", done.text());
            println!(
                "{} areas in {:.0} s, {} tokens read and {} written",
                done.areas - done.left,
                started.elapsed().as_secs_f64(),
                count(done.used.tokens_in),
                count(done.used.tokens_out)
            );
            if let Some(t) = done.trouble {
                bail!("{}", t.text(kind));
            }
            Ok(())
        }
        Command::Checks { work, asked, most } => print_checks(&work, asked, most),
        Command::Ai { ask } => {
            for kind in ai::Kind::ALL {
                let state = ai::check(kind, None, ask);
                let version = state.version.unwrap_or_default();
                match state.trouble {
                    None => println!("{}: ready ({version})", kind.product()),
                    Some(t) => println!("{}. See {}", t.text(kind), kind.page()),
                }
                if let Some(p) = state.program {
                    println!("  {}", p.path.display());
                }
            }
            Ok(())
        }
        Command::Mcp(server) => Ok(server.run()?),
        Command::Verify { work } => {
            let manifest = with_progress(|p| Ok(verify(&work, p)?))?;
            println!(
                "OK: all {} points in {} tiles match",
                count(manifest.totals().kept),
                count(manifest.tiles.len() as u64)
            );
            Ok(())
        }
        Command::Fit {
            what,
            work,
            within,
            max_ram,
            threads,
            no_gpu,
        } => {
            let started = Instant::now();
            let shift = WorkFolder::existing(&work)?.load_complete()?.origin_shift;
            let options = IngestOptions {
                region: within.map(|r| Region {
                    center: [0, 1, 2].map(|i| r.center[i] - shift[i]),
                    ..r
                }),
                gpu: !no_gpu,
                ..options(max_ram, threads)
            };
            // Earlier steps are done first where needed.
            with_progress(|p| {
                gpu::note(&options, p);
                Ok(thin(&work, &options, p)?)
            })?;
            if !work.join("levels.json").exists() {
                let found = with_progress(|p| Ok(levels(&work, &options, false, p)?))?;
                print_levels(&found);
            }
            // The points are sorted once, after the last step.
            let earlier = IngestOptions {
                sort_later: matches!(what, What::All),
                ..options.clone()
            };
            if matches!(what, What::All | What::Ducts) {
                let first = IngestOptions {
                    anew: matches!(what, What::All),
                    ..earlier.clone()
                };
                let ducts = with_progress(|p| Ok(fit_ducts(&work, &first, p)?))?;
                print_ducts(&ducts);
            }
            if matches!(what, What::All | What::Pipes) {
                let pipes = with_progress(|p| Ok(fit_pipes(&work, &earlier, p)?))?;
                print_pipes(&pipes);
            }
            if matches!(what, What::All | What::Building) {
                let b = with_progress(|p| Ok(fit_building(&work, &earlier, p)?))?;
                print_building(&b);
            }
            if matches!(what, What::All | What::Beams) {
                let b = with_progress(|p| Ok(fit_beams(&work, &earlier, p)?))?;
                println!("Found {} beams", b.elements.len());
                print_counts(&b.elements, |e| e.kind.as_deref().unwrap_or("Beams"));
                print_left_out(&[], b.kept_in);
            }
            if matches!(what, What::All | What::Hung) {
                let h = with_progress(|p| Ok(fit_hung(&work, &earlier, p)?))?;
                print_hung(&h);
            }
            if matches!(what, What::All | What::Fitout) {
                let f = with_progress(|p| Ok(fit_fitout(&work, &options, p)?))?;
                print_fitout(&f);
            }
            if matches!(what, What::All | What::Detail) {
                let d = with_progress(|p| Ok(detail(&work, &options, p)?))?;
                print_details(&d);
            }
            println!("Finished in {}", duration(started.elapsed()));
            Ok(())
        }
        Command::Export {
            work,
            out,
            types,
            levels,
            by_level,
            overwrite,
            threads,
        } => {
            let started = Instant::now();
            let what = ExportOptions {
                types,
                levels,
                by_level,
                overwrite,
            };
            let run = options(IngestOptions::default().max_ram, threads);
            let files = with_progress(|p| Ok(export(&work, &out, &what, &run, p)?))?;
            for f in &files {
                println!(
                    "{:<26} {:>14} points   {:>9}",
                    f.file,
                    count(f.points),
                    size(f.bytes)
                );
            }
            if files.is_empty() {
                println!("There are no points of these types; run s2p fit first");
            }
            println!("Finished in {}", duration(started.elapsed()));
            Ok(())
        }
        Command::Save {
            work,
            out,
            scan,
            detailed,
        } => {
            let scan = scans_in(&scan)?;
            let started = Instant::now();
            let s = with_progress(|p| Ok(save_project(&work, &out, &scan, detailed, p)?))?;
            println!(
                "Saved {} elements in {} files, {}, in {}",
                count(s.elements as u64),
                count(s.files as u64),
                size(s.bytes),
                duration(started.elapsed())
            );
            if let Some(missing) = s.missing() {
                println!("{missing}");
            }
            Ok(())
        }
        Command::Score {
            found,
            truth,
            list,
            work,
        } => {
            let found = ElementsFile::load(&found)?;
            let truth = ElementsFile::load(&truth)?;
            for (class, name, least) in [
                (ItemType::Pipe, "pipe", MIN_OD_M),
                (ItemType::Duct, "duct", MIN_SIZE_M),
            ] {
                let any = |f: &ElementsFile| f.elements.iter().any(|e| e.class == class);
                if any(&found) || any(&truth) {
                    println!("{}", class.label());
                    print_score(&score(&found, &truth, class, least, &[]), name);
                }
            }
            let found = found.relative_to(truth.origin_shift);
            print!(
                "All types, by length\n{}",
                table(&score_types(&found, &truth))
            );
            for s in score_parts(&found, &truth) {
                println!("{s}");
            }
            if let Some(work) = work {
                let (folder, manifest) = open_to_look(&work)?;
                let has = |e: &&Element| e.detail.as_ref().is_some_and(|d| d.replaces);
                let machines = (truth.elements.iter())
                    .filter(|e| e.class == ItemType::Equipment)
                    .filter(has);
                for t in machines {
                    let [plain, full] = share_on(&folder, &manifest, t, &found.elements, 0.02)?;
                    println!(
                        "{}: {:.0} % of its points within 20 mm, {:.0} % in the detailed model",
                        t.id,
                        plain * 100.0,
                        full * 100.0
                    );
                }
            }
            if list {
                for line in mistakes(&found, &truth) {
                    println!("{line}");
                }
            }
            Ok(())
        }
        Command::Synth {
            file,
            scans,
            points,
            xyz,
            seed,
            building,
            detailed,
            noise_mm,
            invalid_pct,
            no_color,
            force,
        } => {
            if !(0.0..=50.0).contains(&noise_mm) {
                bail!("--noise-mm must be 0 to 50");
            }

            if file.exists() && !force {
                bail!("the file already exists; add --force to replace it");
            }
            let options = SynthOptions {
                scans,
                points,
                xyz: match xyz {
                    Xyz::Scaled => XyzStorage::Scaled,
                    Xyz::F32 => XyzStorage::F32,
                    Xyz::F64 => XyzStorage::F64,
                },
                seed,
                invalid_percent: invalid_pct,
                color: !no_color,
                building: match building {
                    Kind::Standard => BuildingKind::Standard,
                    Kind::Varied => BuildingKind::Varied,
                    Kind::Room => BuildingKind::Room,
                    Kind::Ducts => BuildingKind::Ducts,
                    Kind::Offices => BuildingKind::Offices,
                    Kind::Services => BuildingKind::Services,
                    Kind::Halls => BuildingKind::Halls,
                },
                noise_m: noise_mm / 1000.0,
                detailed,
                ..SynthOptions::default()
            };

            with_progress(|p| {
                p.points_total.store(points, Relaxed);
                Ok(synth(&file, &options, |n| p.add_points(n))?)
            })?;
            let bytes = std::fs::metadata(&file)
                .context("cannot read file size")?
                .len();
            println!("Wrote {} points, {}", count(points), size(bytes));
            Ok(())
        }
    }
}

fn parse_box(text: &str) -> std::result::Result<Region, String> {
    text.parse()
}

fn options(max_ram: u64, threads: Option<usize>) -> IngestOptions {
    let defaults = IngestOptions::default();
    IngestOptions {
        max_ram,
        threads: threads.unwrap_or(defaults.threads),
        ..defaults
    }
}

/// Number, length and how many need a look, per name.
fn print_counts<'a>(elements: &'a [Element], name: impl Fn(&'a Element) -> &'a str) {
    let mut rows: BTreeMap<&str, (usize, f64, usize)> = BTreeMap::new();
    for e in elements {
        let (a, b) = e.shape.ends();
        let long = (0..3).map(|i| (b[i] - a[i]).powi(2)).sum::<f64>().sqrt();
        let row = rows.entry(name(e)).or_default();
        *row = (
            row.0 + 1,
            row.1 + long,
            row.2 + usize::from(e.needs_check()),
        );
    }
    for (name, (n, m, check)) in rows {
        println!("  {name:<18} {n:>6}   {m:>8.0} m   {check:>5} to check");
    }
}

fn print_left_out(what: &[(usize, &str)], kept_in: Option<&str>) {
    for (n, name) in what.iter().filter(|w| w.0 > 0) {
        println!("Left out {n} {name}");
    }
    if let Some(file) = kept_in {
        println!("The elements that were there before are in {file}");
    }
}

fn print_ducts(d: &Ducts) {
    println!("Found {} straight rectangular ducts", d.elements.len());
    print_counts(&d.elements, |_| "Ducts");
    let left_out = [
        (
            d.attached,
            "boxes that are part of a ceiling, wall or floor",
        ),
        (d.closed, "short boxes with closed ends, such as equipment"),
    ];
    print_left_out(&left_out, d.kept_in);
}

fn print_pipes(p: &Pipes) {
    println!("Found {} straight round elements", p.elements.len());
    print_counts(&p.elements, |e| match (e.class, &e.shape) {
        (ItemType::Duct, Shape::Cylinder { .. }) => "Round ducts",
        (class, _) => class.label(),
    });
    let pipes = p.elements.iter().filter(|e| e.class == ItemType::Pipe);
    let pipes: Vec<Element> = pipes.cloned().collect();
    if !pipes.is_empty() {
        println!("Sizes of the pipes, as measured");
        print_counts(&pipes, |e| {
            let name = e.size.as_ref().and_then(|s| s.nominal.as_deref());
            name.unwrap_or("no standard size")
        });
    }
    let left_out = [
        (p.columns, "upright columns or tanks"),
        (p.posts, "posts, legs and bottles standing on a floor"),
        (p.rounded, "round edges of walls and vehicles"),
        (p.in_rows, "in rows of conduit or cable that touch"),
    ];
    print_left_out(&left_out, p.kept_in);
}

fn print_building(b: &Building) {
    println!("Found {} parts of the building", b.elements.len());
    // Number, amount, unit and how many need a look.
    let mut rows: BTreeMap<(ItemType, &str), (usize, f64, &str, usize)> = BTreeMap::new();
    for e in &b.elements {
        let (amount, unit) = match &e.shape {
            Shape::Slab(s) => (s.area(), "m2"),
            s if e.class == ItemType::Wall => {
                let (a, b) = s.ends();
                ((b[0] - a[0]).hypot(b[1] - a[1]), "m")
            }
            _ => (0.0, ""),
        };
        let row = rows
            .entry((e.class, e.kind.as_deref().unwrap_or("")))
            .or_insert((0, 0.0, unit, 0));
        row.0 += 1;
        row.1 += amount;
        row.3 += usize::from(e.needs_check());
    }
    for ((class, kind), (n, amount, unit, check)) in rows {
        let name = match kind {
            "" => class.label().to_owned(),
            k => format!("{}, {k}", class.label()),
        };
        let amount = match unit {
            "" => String::new(),
            u => format!("{amount:.0} {u}"),
        };
        println!("  {name:<24} {n:>6}   {amount:>9}   {check:>5} to check");
    }
    if !b.columns_before.is_empty() {
        println!(
            "{} of the pipes and ducts turned out to be columns",
            b.columns_before.len()
        );
    }
    print_left_out(&[], b.kept_in);
}

fn print_hung(h: &Hung) {
    println!("Found {} things under the ceilings", h.elements.len());
    print_counts(&h.elements, |e| e.class.label());
    let left_out = [(h.unclear.len(), "long things that could be anything")];
    print_left_out(&left_out, h.kept_in);
}

fn print_details(d: &Details) {
    let [measured, catalog, inferred] = d.bodies;
    println!(
        "Added a detail to {} elements: {measured} bodies measured, {catalog} with sizes from a catalog, {inferred} inferred",
        d.counts.values().sum::<usize>()
    );
    for (class, n) in &d.counts {
        println!("  {:<30} {n:>6}", class.label());
    }
}

fn print_fitout(f: &Fitout) {
    println!(
        "Found {} things on the floors and sprinklers",
        f.elements.len()
    );
    let mut rows: BTreeMap<(ItemType, &str), (usize, usize)> = BTreeMap::new();
    for e in &f.elements {
        let row = rows
            .entry((e.class, e.kind.as_deref().unwrap_or("")))
            .or_default();
        *row = (row.0 + 1, row.1 + usize::from(e.needs_check()));
    }
    for ((class, kind), (n, check)) in rows {
        let name = match kind {
            "" => class.label().to_owned(),
            k => format!("{}, {k}", class.label()),
        };
        println!("  {name:<30} {n:>6}   {check:>5} to check");
    }
    if !f.retold.is_empty() {
        println!("{} earlier elements are parts of these", f.retold.len());
    }
    let left_out = [(f.unclear.len(), "large things that could be anything")];
    print_left_out(&left_out, f.kept_in);
}

fn print_score(s: &Score, name: &str) {
    println!(
        "Found   {:5.1}% of the {name} length that the scan shows ({:.0} of {:.0} m)",
        100.0 * s.found(),
        s.found_m,
        s.true_m
    );
    println!(
        "Correct {:5.1}% of the results ({} of {})",
        100.0 * s.correct(),
        s.right,
        s.results
    );
    println!(
        "Centerline off by {:.1} mm typically, 95% within {:.1} mm",
        1000.0 * s.center_within(0.5),
        1000.0 * s.center_within(0.95)
    );
    if !s.wrong.is_empty() {
        println!("Wrong:  {}", s.wrong.join(", "));
    }
    if !s.missed.is_empty() {
        println!("Missed: {}", s.missed.join(", "));
    }
}

fn print_levels(l: &Levels) {
    let line = |name: &str, floor: f64, ceiling: Option<f64>, last: String| {
        // Whole millimeters, and no minus sign before zero.
        let mm = |z: f64| (z * 1000.0).round() / 1000.0 + 0.0;
        let floor = mm(floor);
        let ceiling = match ceiling {
            Some(z) => format!("ceiling {:>8.3} m", mm(z)),
            None => "no ceiling".into(),
        };
        println!("{name:<12} floor {floor:>8.3} m   {ceiling:<18}   {last}");
    };
    let found = |d: &Detected| {
        for (l, area) in d.levels.iter().zip(&d.area_m2) {
            line(&l.name, l.z_floor, l.z_ceiling, format!("{area:.0} m2"));
        }
        for n in &d.not_used {
            println!("Not used:    {:.3} m, {:.0} m2, {}", n.z, n.area_m2, n.why);
        }
        if !d.scanner_positions_used {
            println!("The scan has no usable scanner positions, so check the floors");
        }
    };
    if l.file.edited() {
        println!("Kept your changes in levels.json:");
        for l in l.file.resolved([0.0; 3]) {
            let by = if l.origin == "user" {
                "changed by hand"
            } else {
                ""
            };
            line(&l.name, l.z_floor, l.z_ceiling, by.into());
        }
        println!("The scan itself shows (use --reset to go back to this):");
        found(&l.detected);
    } else {
        found(&l.detected);
        println!("To correct a floor, edit levels.json in the work folder");
    }
}

fn print_checks(work: &Path, asked: bool, most: usize) -> Result<()> {
    let (folder, manifest) = open_to_look(work)?;
    let [file, unclear] = load_both(&folder, &manifest)?;
    let mut list = checks(&file, &unclear);
    let how_many = |f: fn(&checks::Check) -> bool| {
        let n = list.iter().filter(|c| f(c)).count();
        count(n as u64)
    };
    let asks = match list.iter().filter(|c| c.is_asked()).count() {
        1 => "1 question".to_owned(),
        n => format!("{} questions", count(n as u64)),
    };
    println!(
        "{asks}, {} that the search was not sure of, {} that it could not tell",
        how_many(|c| !c.is_asked() && !c.is_unclear()),
        how_many(|c| !c.is_asked() && c.is_unclear()),
    );
    list.retain(|c| c.is_asked() || !asked);
    checks::sort(&mut list, &file, checks::Order::Near);
    for c in list.iter().take(most) {
        let m = c.middle();
        let m = [0, 1, 2].map(|i| m[i] + file.origin_shift[i]);
        println!(
            "\n{}{}, {}, at {:.2}, {:.2}, {:.2} m, {}",
            c.ids[0],
            match c.ids.len() {
                1 => String::new(),
                n => format!(" and {} more", n - 1),
            },
            c.level,
            m[0],
            m[1],
            m[2],
            if c.is_unmeasured() {
                "not measured".to_owned()
            } else if c.is_unclear() {
                "type not known".to_owned()
            } else {
                format!("{:.0} % sure", c.sure() * 100.0)
            }
        );
        if let Some(q) = &c.question {
            println!("  {} asks: {q}", c.by.as_deref().unwrap_or("A review"));
        }
        if let Some(why) = &c.why {
            println!("  Reason: {why}");
        }
        if !c.options.is_empty() {
            let or: Vec<&str> = c.options.iter().map(|t| t.id()).collect();
            println!("  Or: {}", or.join(", "));
        }
    }
    if list.len() > most {
        println!("\n{} more", count((list.len() - most) as u64));
    }
    Ok(())
}

fn print_info(info: &s2p_core::info::Info) {
    const SHOW: usize = 20;
    println!("Kind:    {}", info.kind);
    println!("Size:    {}", size(info.bytes));
    println!("Scans:   {}", info.scans.len());
    println!("Points:  {}", count(info.points()));
    println!("Photos:  {} (not opened)", info.photos);
    println!("Units:   {}", units_of(info.unit_m));
    if let Some([x, y, z]) = info.size() {
        println!("Extent:  about {x:.1} x {y:.1} x {z:.1} of these units");
    }
    println!(
        "Ingest:  {} of tiles, {} free space needed while running",
        size(info.tile_bytes()),
        size(info.tile_bytes() * 2)
    );
    for s in info.scans.iter().take(SHOW) {
        let yes = |b: bool| if b { "yes" } else { "no" };
        println!(
            "  Scan {}: {} points; {}; pose {}; color {}; intensity {}; scanner {}",
            usize::from(s.scan.index) + 1,
            count(s.scan.points),
            s.coordinates,
            yes(s.scan.pose.is_some()),
            yes(s.scan.has_color),
            yes(s.scan.has_intensity),
            s.scanner.as_deref().unwrap_or("not stated"),
        );
    }
    if info.scans.len() > SHOW {
        println!("  ... and {} more", info.scans.len() - SHOW);
    }
    print_warnings(info.scans.iter().map(|s| &s.scan));
}

fn units_of(unit_m: Option<[f64; 2]>) -> String {
    let name = |m: f64| Unit::of(m).map_or(format!("{m} m"), |u| u.to_string());
    match unit_m {
        None => "not stated; read as meters unless you give --units".into(),
        Some([a, b]) if a == b => name(a),
        Some([a, b]) => format!("{}, heights in {}", name(a), name(b)),
    }
}

fn print_warnings<'a>(scans: impl Iterator<Item = &'a s2p_core::manifest::Scan>) {
    for scan in scans {
        for w in &scan.warnings {
            println!("Warning, scan {}: {w}", usize::from(scan.index) + 1);
        }
    }
}

fn print_result(m: &Manifest) {
    let t = m.totals();
    let scans = m.scans.len();
    let plural = if scans == 1 { "" } else { "s" };
    println!(
        "Read:     {} points from {scans} scan{plural}",
        count(t.read)
    );
    println!(
        "Stored:   {} points in {} tiles",
        count(t.kept),
        m.tiles.len()
    );
    for (n, why) in [
        (t.invalid, "marked invalid by the scanner"),
        (t.direction_only, "without a distance"),
        (t.out_of_range, "not a number or absurdly far away"),
    ] {
        if n > 0 {
            println!("Left out: {} points {why}", count(n));
        }
    }
    if m.origin_shift != [0.0; 3] {
        println!("Origin shift: {:?} m", m.origin_shift);
    }
    print_warnings(m.scans.iter());
}

/// Runs a job while showing its progress on stderr.
fn with_progress<T>(job: impl FnOnce(&Progress) -> Result<T>) -> Result<T> {
    let progress = Progress::new();
    let (done, waiting) = channel::<()>();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let started = Instant::now();
            let waiting = waiting;
            let mut told = 0;
            let mut tell = || {
                // Someone may be in the middle of a sentence.
                for note in progress.notes(told).iter().take_while(|n| !n.open) {
                    told += 1;
                    match &note.who {
                        Some(who) => eprintln!("[{who}] {}", note.text),
                        None => eprintln!("{}", note.text),
                    }
                }
            };
            while let Err(RecvTimeoutError::Timeout) = waiting.recv_timeout(Duration::from_secs(2))
            {
                tell();
                eprintln!("{}", progress_line(&progress, started.elapsed()));
            }
            tell();
        });
        let result = job(&progress);
        drop(done);
        result
    })
}

fn progress_line(p: &Progress, elapsed: Duration) -> String {
    let get = |v: &AtomicU64| v.load(Relaxed);
    let (copied, bytes) = (get(&p.bytes_done), get(&p.bytes_total));
    if bytes > 0 {
        return format!("{} of {}", size(copied), size(bytes));
    }
    let (tiles, tiles_total) = (get(&p.tiles_done), get(&p.tiles_total));
    if tiles_total > 0 {
        return format!("{} of {} tiles", count(tiles), count(tiles_total));
    }
    let (points, total) = (get(&p.points_done), get(&p.points_total));
    if total == 0 {
        return "Starting".into();
    }
    let read_now = points.saturating_sub(get(&p.points_resumed));
    let per_second = read_now as f64 / elapsed.as_secs_f64();
    format!(
        "{}% of {} points, {:.1} M per second",
        points * 100 / total,
        count(total),
        per_second / 1e6
    )
}

fn size(bytes: u64) -> String {
    match bytes {
        0..1_000_000 => format!("{:.1} KB", bytes as f64 / 1e3),
        1_000_000..1_000_000_000 => format!("{:.1} MB", bytes as f64 / 1e6),
        _ => format!("{:.1} GB", bytes as f64 / 1e9),
    }
}

fn duration(d: Duration) -> String {
    let s = d.as_secs();
    if s < 60 {
        format!("{:.1} s", d.as_secs_f64())
    } else {
        format!("{} min {} s", s / 60, s % 60)
    }
}

/// Splits "1.5GB" into 1.5 and "GB".
fn number_and_unit(text: &str) -> Result<(f64, String), String> {
    let text = text.trim();
    let at = text
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(text.len());
    let number: f64 = text[..at]
        .parse()
        .map_err(|_| format!("'{text}' is not a number"))?;
    Ok((number, text[at..].trim().to_ascii_uppercase()))
}

/// Folders stand for all scan files in them, and `*.las` for those of one
/// kind, as Windows does not list them itself.
fn scans_in(given: &[PathBuf]) -> Result<Vec<PathBuf>> {
    let mut out = vec![];
    for path in given {
        let ending = |p: &Path| {
            let ending = p.extension().unwrap_or_default();
            ending.to_string_lossy().to_ascii_lowercase()
        };
        let every = path.file_stem().is_some_and(|s| s == "*");
        let folder = match path.parent() {
            _ if path.is_dir() => path.as_path(),
            Some(p) if every && p.as_os_str().is_empty() => Path::new("."),
            Some(p) if every => p,
            _ => {
                out.push(path.clone());
                continue;
            }
        };
        let list = std::fs::read_dir(folder)
            .with_context(|| format!("cannot list {}", folder.display()))?;
        let before = out.len();
        for entry in list {
            let file = entry?.path();
            let wanted = if every {
                ending(&file) == ending(path)
            } else {
                ENDINGS.contains(&ending(&file).as_str())
            };
            if wanted && file.is_file() {
                out.push(file);
            }
        }
        anyhow::ensure!(out.len() > before, "no scan files in {}", path.display());
    }
    Ok(out)
}

fn parse_unit(text: &str) -> Result<Unit, String> {
    Unit::from_short(text).ok_or_else(|| "one of m, ft, usft, in, cm, mm".into())
}

fn parse_bytes(text: &str) -> Result<u64, String> {
    let (n, unit) = number_and_unit(text)?;
    let scale = match unit.as_str() {
        "GB" | "G" => 1u64 << 30,
        "MB" | "M" => 1 << 20,
        _ => return Err("give a unit, such as 6GB or 800MB".into()),
    };
    Ok((n * scale as f64) as u64)
}

/// A type by its name in elements.json or in the viewer: `cable_tray`,
/// `Cable tray`, `pipes`.
fn parse_type(text: &str) -> Result<ItemType, String> {
    let plain = |t: &str| t.trim().to_lowercase().replace(['-', ' '], "_");
    let wanted = plain(text);
    let found = ItemType::ALL
        .into_iter()
        .find(|t| wanted == t.id() || wanted == plain(t.label()));
    found.ok_or_else(|| {
        let all: Vec<&str> = ItemType::ALL.iter().map(|t| t.id()).collect();
        format!("the types are {}", all.join(", "))
    })
}

fn parse_count(text: &str) -> Result<u64, String> {
    let (n, unit) = number_and_unit(text)?;
    let scale = match unit.as_str() {
        "" => 1.0,
        "K" => 1e3,
        "M" => 1e6,
        "B" => 1e9,
        _ => return Err("use a number such as 500K, 10M or 1.9B".into()),
    };
    Ok((n * scale).round() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_sizes_and_counts() {
        assert_eq!(parse_bytes("6GB"), Ok(6 << 30));
        assert_eq!(parse_bytes("1.5 gb"), Ok(3 << 29));
        assert!(parse_bytes("6").is_err());
        assert!(parse_bytes("GB").is_err());
        assert_eq!(parse_count("1.9B"), Ok(1_900_000_000));
        assert_eq!(parse_count("250"), Ok(250));
        assert!(parse_count("10X").is_err());
    }

    #[test]
    fn reads_a_box() {
        let b = parse_box("10, -20,3,4,6,8,90").unwrap();
        assert_eq!((b.center, b.half), ([10.0, -20.0, 3.0], [2.0, 3.0, 4.0]));
        assert!((b.turn - std::f64::consts::FRAC_PI_2).abs() < 1e-12);
        assert_eq!(parse_box("1,2,3,4,5,6").unwrap().turn, 0.0);
        assert!(parse_box("1,2,3,4,5").is_err());
        assert!(parse_box("1,2,3,4,0,6").is_err());
    }

    #[test]
    fn finds_types_by_name() {
        for name in ["cable_tray", "Cable tray", "cable-tray"] {
            assert_eq!(parse_type(name), Ok(ItemType::CableTray));
        }
        assert_eq!(parse_type("Pipes"), Ok(ItemType::Pipe));
        assert!(parse_type("pip").is_err());
    }

    #[test]
    fn formats_for_people() {
        assert_eq!(count(1_234_567), "1,234,567");
        assert_eq!(count(12), "12");
        assert_eq!(size(25_000_000_000), "25.0 GB");
    }
}
