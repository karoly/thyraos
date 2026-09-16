//! The demo's dataset as `tools/neutron/prepare_bearing.py` lays it
//! out: a directory with `manifest.txt` (`rate_hz N`, then one line per
//! record: `file class held_out label`) and one little-endian float32
//! file per record, already decimated to the streaming rate. The source
//! is "Bearing database, Evaluation of isolated cases" (Zenodo record
//! 8241764, CC-BY 4.0), kept outside the tree; the trainer reads the
//! same files with the same cut, so the accuracy the host reports and
//! the one training reports are over the same windows.

// The stream command of phase 3 reads the fields the inventory does not.
#![allow(dead_code)]

use std::fs;
use std::path::{Path, PathBuf};

use thyra_npu_demo_wire as wire;

/// One record of one sensor, in the dataset's own units.
pub struct Recording {
    pub path: PathBuf,
    pub class: u8,
    pub label: String,
    /// True for the records training never sees.
    pub held_out: bool,
    pub samples: Vec<f32>,
}

pub struct Dataset {
    pub rate_hz: u16,
    pub records: Vec<Recording>,
}

/// Read the manifest and every record it names.
pub fn load(dir: &Path) -> Result<Dataset, String> {
    let manifest = dir.join("manifest.txt");
    let text = fs::read_to_string(&manifest).map_err(|e| format!("{}: {e}", manifest.display()))?;
    let mut lines = text.lines();
    let rate_hz = lines
        .next()
        .and_then(|l| l.strip_prefix("rate_hz "))
        .and_then(|r| r.trim().parse().ok())
        .ok_or_else(|| format!("{}: first line must be `rate_hz N`", manifest.display()))?;
    let mut records = Vec::new();
    for line in lines {
        let f: Vec<&str> = line.split_whitespace().collect();
        if f.is_empty() {
            continue;
        }
        if f.len() != 4 {
            return Err(format!("{}: bad line `{line}`", manifest.display()));
        }
        let path = dir.join(f[0]);
        let bytes = fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let samples = bytes.chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect();
        let class = f[1].parse().map_err(|_| format!("{}: bad class in `{line}`", manifest.display()))?;
        records.push(Recording { path, class, label: f[3].to_string(), held_out: f[2] == "1", samples });
    }
    Ok(Dataset { rate_hz, records })
}

/// One window ready for the wire: quantized 8-bit samples.
pub struct Cut<'a> {
    pub rec: &'a Recording,
    pub start: usize,
    pub q: Vec<i8>,
}

/// Cut `w`-sample windows from every record, `step` samples apart. A
/// window carries no mean (the trainer removes it the same way), and
/// is quantized as the model's input domain: `round(x / scale) +
/// zero_point`, clamped.
pub fn cut<'a>(recs: &'a [Recording], w: usize, step: usize, scale: f32, zero_point: i8) -> Vec<Cut<'a>> {
    let mut out = Vec::new();
    for rec in recs {
        let mut start = 0;
        while start + w <= rec.samples.len() {
            let win = &rec.samples[start..start + w];
            let mean = win.iter().sum::<f32>() / w as f32;
            let q = win
                .iter()
                .map(|&x| (((x - mean) / scale).round() as i32 + zero_point as i32).clamp(-128, 127) as i8)
                .collect();
            out.push(Cut { rec, start, q });
            start += step;
        }
    }
    out
}

/// Print what the directory holds, per class, and the window count at
/// the given cut.
pub fn inventory(dir: &Path, w: usize) -> i32 {
    let ds = match load(dir) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    println!("  {} records at {} Hz", ds.records.len(), ds.rate_hz);
    for (class, name) in wire::CLASS_NAMES.iter().enumerate() {
        let mine: Vec<&Recording> = ds.records.iter().filter(|r| r.class as usize == class).collect();
        let n: usize = mine.iter().map(|r| r.samples.len()).sum();
        let held = mine.iter().filter(|r| r.held_out).count();
        let secs = n as f32 / ds.rate_hz as f32;
        println!("  {name:16}: {:2} records ({held} held out), {n:8} samples, {secs:.0} s", mine.len());
        for r in &mine {
            let rms = (r.samples.iter().map(|x| x * x).sum::<f32>() / r.samples.len().max(1) as f32).sqrt();
            println!("      {:28} {}rms {rms:.3}", r.label, if r.held_out { "held out, " } else { "" });
        }
    }
    let train = cut(&ds.records, w, w / 2, 1.0, 0).iter().filter(|c| !c.rec.held_out).count();
    let held = cut(&ds.records, w, w, 1.0, 0).iter().filter(|c| c.rec.held_out).count();
    println!("  windows of {w}: {train} for training (half overlapping), {held} held out (no overlap)");
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_manifest_and_its_records_load() {
        let dir = std::env::temp_dir().join(format!("thyra-bearing-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let mut bytes = Vec::new();
        for x in [0.0f32, 1.4, 1.6, -200.0, 200.0, 3.0] {
            bytes.extend_from_slice(&x.to_le_bytes());
        }
        fs::write(dir.join("a.f32"), &bytes).unwrap();
        fs::write(dir.join("manifest.txt"), "rate_hz 5000\na.f32 2 1 rec_a\n\n").unwrap();
        let ds = load(&dir).unwrap();
        assert_eq!(ds.rate_hz, 5000);
        assert_eq!(ds.records.len(), 1);
        assert_eq!(ds.records[0].class, 2);
        assert!(ds.records[0].held_out);
        assert_eq!(ds.records[0].samples, vec![0.0, 1.4, 1.6, -200.0, 200.0, 3.0]);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn windows_lose_their_mean_and_quantize_with_clamping() {
        let rec = Recording { path: PathBuf::new(), class: 1, label: "r".into(), held_out: false, samples: vec![1.0, 2.4, 2.6, -199.0, 200.0, 3.0] };
        let cuts = cut(std::slice::from_ref(&rec), 4, 2, 1.0, 0);
        assert_eq!(cuts.len(), 2);
        // Window mean is -48.25: quantized after removing it.
        assert_eq!(cuts[0].q, vec![49, 51, 51, -128]);
        assert_eq!(cuts[1].start, 2);
        assert_eq!(cuts[1].q, vec![1, -128, 127, 1]);
    }
}
