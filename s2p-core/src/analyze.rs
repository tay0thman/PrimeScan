//! All steps from an ingested scan to its elements, in the order that tells
//! them apart best.

use crate::beams::{fit_beams, Beams};
use crate::building::{fit_building, Building};
use crate::detail::{detail, Details};
use crate::ducts::{fit_ducts, Ducts};
use crate::error::Result;
use crate::fitout::{fit_fitout, Fitout};
use crate::gpu;
use crate::hung::{fit_hung, Hung};
use crate::ingest::IngestOptions;
use crate::items::ItemType;
use crate::levels::{levels, LevelsFile};
use crate::manifest::WorkFolder;
use crate::pipes::{fit_pipes, Pipes};
use crate::progress::Progress;
use crate::thin::thin;
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Thin,
    Levels,
    Ducts,
    Pipes,
    Building,
    Beams,
    Hung,
    Fitout,
    Detail,
}

impl Step {
    pub const ALL: [Step; 9] = [
        Step::Thin,
        Step::Levels,
        Step::Ducts,
        Step::Pipes,
        Step::Building,
        Step::Beams,
        Step::Hung,
        Step::Fitout,
        Step::Detail,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Step::Thin => "Preparing the scan",
            Step::Levels => "Finding the floors of the building",
            Step::Ducts => "Finding ducts",
            Step::Pipes => "Finding pipes and conduit",
            Step::Building => "Finding walls, doors, windows, floors and ceilings",
            Step::Beams => "Finding beams",
            Step::Hung => "Finding lights, hangers, unistrut, cable tray and small conduit",
            Step::Fitout => "Finding stairs, railings, equipment, sprinklers and parking spaces",
            Step::Detail => "Adding profiles and parts for a detailed model",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Analysis {
    pub ducts: Ducts,
    pub pipes: Pipes,
    pub building: Building,
    pub beams: Beams,
    pub hung: Hung,
    pub fitout: Fitout,
    pub details: Details,
}

impl Analysis {
    /// How many of each type were found.
    pub fn counts(&self) -> BTreeMap<ItemType, usize> {
        let mut counts: BTreeMap<ItemType, usize> = BTreeMap::new();
        let found = [
            &self.ducts.elements,
            &self.pipes.elements,
            &self.building.elements,
            &self.beams.elements,
            &self.hung.elements,
            &self.fitout.elements,
        ];
        for e in found.into_iter().flatten() {
            *counts.entry(e.class).or_default() += 1;
        }
        let retold = [
            &self.building.columns_before,
            &self.hung.retold,
            &self.fitout.retold,
        ];
        for e in retold.into_iter().flatten() {
            if let Some(n) = counts.get_mut(&e.class) {
                *n -= (*n).min(1);
            }
        }
        counts.retain(|_, n| *n > 0);
        counts
    }
}

/// Runs all steps, or those that are still needed. Only finds elements in
/// `options.region`, if there is one. The log tells the steps and what they
/// found.
pub fn analyze(work: &Path, options: &IngestOptions, progress: &Progress) -> Result<Analysis> {
    let begin = |s: Step| progress.step(s.label());
    begin(Step::Thin);
    thin(work, options, progress)?;
    begin(Step::Levels);
    if !WorkFolder::existing(work)?.levels_path().exists() {
        levels(work, options, false, progress)?;
    }
    let names = LevelsFile::load(&WorkFolder::existing(work)?.levels_path())?;
    let names: Vec<String> = names.levels.into_iter().map(|l| l.name).collect();
    progress.note(format!(
        "The building has {} levels: {}",
        names.len(),
        names.join(", ")
    ));
    gpu::note(options, progress);
    // The points are sorted once, after the last step.
    let earlier = IngestOptions {
        sort_later: true,
        ..options.clone()
    };
    begin(Step::Ducts);
    let first = IngestOptions {
        anew: true,
        ..earlier.clone()
    };
    let ducts = fit_ducts(work, &first, progress)?;
    begin(Step::Pipes);
    let pipes = fit_pipes(work, &earlier, progress)?;
    begin(Step::Building);
    let building = fit_building(work, &earlier, progress)?;
    begin(Step::Beams);
    let beams = fit_beams(work, &earlier, progress)?;
    begin(Step::Hung);
    let hung = fit_hung(work, &earlier, progress)?;
    begin(Step::Fitout);
    let fitout = fit_fitout(work, options, progress)?;
    begin(Step::Detail);
    let details = detail(work, options, progress)?;
    Ok(Analysis {
        ducts,
        pipes,
        building,
        beams,
        hung,
        fitout,
        details,
    })
}
