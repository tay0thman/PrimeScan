//! Summary of a scan file from its header. Photos are never opened.

use crate::clouds::{kind_of, Cloud, Kind};
use crate::error::{Context, Result};
use crate::ingest::{describe_scan, open_source, scans_of};
use crate::manifest::Scan;
use crate::tile::RECORD_BYTES;
use e57::{PointCloud, RecordDataType, RecordName};
use std::fs;
use std::path::Path;

#[derive(Debug)]
pub struct Info {
    pub kind: Kind,
    pub bytes: u64,
    /// Meters per unit across and up, if the file states its units or its
    /// format has no others.
    pub unit_m: Option<[f64; 2]>,
    /// About where everything begins and ends, in the units of the file. Not
    /// known for E57 files, and for those that are compressed as a whole.
    pub span: Option<[[f64; 3]; 2]>,
    pub scans: Vec<ScanInfo>,
    /// Number of photos listed. They are never opened.
    pub photos: usize,
}

#[derive(Debug)]
pub struct ScanInfo {
    pub scan: Scan,
    pub coordinates: String,
    /// Vendor and model as stated by the file.
    pub scanner: Option<String>,
}

impl Info {
    pub fn points(&self) -> u64 {
        self.scans.iter().map(|s| s.scan.points).sum()
    }

    /// How large it is, in the units of the file.
    pub fn size(&self) -> Option<[f64; 3]> {
        let [lo, hi] = self.span?;
        Some([0, 1, 2].map(|i| hi[i] - lo[i]))
    }

    /// Size of the finished tiles if every point is valid. Ingest briefly
    /// needs twice this.
    pub fn tile_bytes(&self) -> u64 {
        self.points() * RECORD_BYTES as u64
    }
}

pub fn info(source: &Path) -> Result<Info> {
    let kind = kind_of(source)?;
    let bytes = fs::metadata(source)
        .context(|| "cannot open the scan file".into())?
        .len();
    if kind != Kind::E57 {
        let cloud = Cloud::open(source, kind)?;
        let own = |scan| ScanInfo {
            scan,
            coordinates: cloud.storage.clone(),
            scanner: None,
        };
        return Ok(Info {
            kind: cloud.kind,
            bytes,
            unit_m: cloud.meters,
            span: cloud.span()?,
            scans: scans_of(&cloud).into_iter().map(own).collect(),
            photos: 0,
        });
    }
    let reader = open_source(source)?;
    let mut scans = Vec::new();
    for (i, mut cloud) in reader.pointclouds().into_iter().enumerate() {
        let coordinates = coordinate_storage(&cloud);
        let parts = [cloud.sensor_vendor.clone(), cloud.sensor_model.clone()];
        let scanner = parts.into_iter().flatten().collect::<Vec<_>>().join(" ");
        scans.push(ScanInfo {
            scan: describe_scan(i.min(usize::from(u16::MAX)) as u16, &mut cloud)?,
            coordinates,
            scanner: (!scanner.trim().is_empty()).then_some(scanner),
        });
    }
    Ok(Info {
        kind,
        bytes,
        unit_m: Some([1.0; 2]),
        span: None,
        scans,
        photos: reader.images().len(),
    })
}

fn coordinate_storage(cloud: &PointCloud) -> String {
    let find = |name| cloud.prototype.iter().find(|r| r.name == name);
    let (kind, record) = match (
        find(RecordName::CartesianX),
        find(RecordName::SphericalRange),
    ) {
        (Some(r), _) => ("xyz", r),
        (None, Some(r)) => ("spherical", r),
        (None, None) => return "none".into(),
    };
    let storage = match &record.data_type {
        RecordDataType::Single { .. } => "32-bit float".into(),
        RecordDataType::Double { .. } => "64-bit float".into(),
        RecordDataType::ScaledInteger { scale, .. } => {
            format!("scaled integer, {} mm", scale * 1000.0)
        }
        RecordDataType::Integer { .. } => "integer".into(),
    };
    format!("{kind}, {storage}")
}
