//! Builds a GTFS zip from config.toml + extracted/*.csv timetable matrices.
//! Matrix format: header `stop_id,printed_name,<train>...`; rows in running
//! order; cells are HH:MM or `-` (train does not stop).
use anyhow::{bail, Context, Result};
use serde::Deserialize;
use std::{collections::HashMap, fs, io::Write, path::{Path, PathBuf}};

#[derive(Deserialize)]
struct Config {
    agency: toml::Table,
    route: toml::Table,
    feed_info: toml::Table,
    timetables: Vec<Timetable>,
    services: Vec<Service>,
    #[serde(default)]
    trip_services: HashMap<String, String>,
    stops: Vec<Stop>,
}
#[derive(Deserialize)]
struct Timetable { file: String, direction_id: u8, headsign: String }
#[derive(Deserialize)]
struct Service { service_id: String, days: Vec<String> }
#[derive(Deserialize)]
struct Stop { stop_id: String, stop_name: String, stop_lat: f64, stop_lon: f64, #[allow(dead_code)] osm_way: Option<u64> }

pub struct StopTime { pub stop_id: String, pub time: String }
pub struct Trip { pub name: String, pub stop_times: Vec<StopTime> }

fn parse_time(s: &str) -> Result<u32> {
    let (h, m) = s.split_once(':').with_context(|| format!("bad time {s:?}"))?;
    let (h, m): (u32, u32) = (h.parse()?, m.parse()?);
    if m > 59 { bail!("bad minutes in {s:?}") }
    Ok(h * 60 + m)
}

/// Parse a matrix CSV into trips, validating that times strictly increase.
pub fn parse_matrix(text: &str) -> Result<Vec<Trip>> {
    let mut rdr = csv::ReaderBuilder::new().from_reader(text.as_bytes());
    let headers = rdr.headers()?.clone();
    let mut trips: Vec<Trip> = headers.iter().skip(2)
        .map(|n| Trip { name: n.to_string(), stop_times: vec![] }).collect();
    for rec in rdr.records() {
        let rec = rec?;
        for (i, trip) in trips.iter_mut().enumerate() {
            let cell = rec.get(i + 2).unwrap_or("-").trim();
            if cell != "-" && !cell.is_empty() {
                parse_time(cell)?;
                trip.stop_times.push(StopTime { stop_id: rec[0].to_string(), time: cell.to_string() });
            }
        }
    }
    for t in &trips {
        if t.stop_times.len() < 2 { bail!("trip {} has fewer than 2 stops", t.name) }
        let mut prev = 0;
        for st in &t.stop_times {
            let m = parse_time(&st.time)?;
            if m <= prev && prev != 0 { bail!("trip {}: time {} at {} not increasing", t.name, st.time, st.stop_id) }
            prev = m;
        }
    }
    Ok(trips)
}

fn csv_line(fields: &[&str]) -> String {
    let mut w = csv::Writer::from_writer(vec![]);
    w.write_record(fields).unwrap();
    String::from_utf8(w.into_inner().unwrap()).unwrap()
}
fn table(rows: &[Vec<String>]) -> String {
    rows.iter().map(|r| csv_line(&r.iter().map(String::as_str).collect::<Vec<_>>())).collect()
}
fn tbl_kv(t: &toml::Table) -> String {
    let keys: Vec<&String> = t.keys().collect();
    let vals: Vec<String> = t.values().map(|v| v.as_str().map(String::from).unwrap_or_else(|| v.to_string())).collect();
    table(&[keys.iter().map(|k| k.to_string()).collect(), vals])
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let arg = |f: &str, d: &str| args.iter().position(|a| a == f).and_then(|i| args.get(i + 1)).cloned().unwrap_or(d.into());
    let cfg_path = PathBuf::from(arg("--config", "config.toml"));
    let out = PathBuf::from(arg("--out", "build"));
    let base = cfg_path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let cfg: Config = toml::from_str(&fs::read_to_string(&cfg_path)?)?;

    let stop_ids: Vec<&str> = cfg.stops.iter().map(|s| s.stop_id.as_str()).collect();
    let svc_ids: Vec<&str> = cfg.services.iter().map(|s| s.service_id.as_str()).collect();
    let route_id = cfg.route["route_id"].as_str().unwrap().to_string();

    let mut trips_rows = vec![vec!["route_id","service_id","trip_id","trip_headsign","trip_short_name","direction_id"].into_iter().map(String::from).collect::<Vec<_>>()];
    let mut st_rows = vec![vec!["trip_id","arrival_time","departure_time","stop_id","stop_sequence","timepoint"].into_iter().map(String::from).collect::<Vec<_>>()];
    for tt in &cfg.timetables {
        let trips = parse_matrix(&fs::read_to_string(base.join(&tt.file)).with_context(|| tt.file.clone())?)?;
        for t in trips {
            let svc = cfg.trip_services.get(&t.name).map(String::as_str).unwrap_or("DAILY");
            if !svc_ids.contains(&svc) { bail!("unknown service {svc} for {}", t.name) }
            let trip_id = format!("{}-{}", t.name, svc);
            trips_rows.push([&route_id, svc, &trip_id, &tt.headsign, &t.name, &tt.direction_id.to_string()].map(String::from).to_vec());
            for (i, st) in t.stop_times.iter().enumerate() {
                if !stop_ids.contains(&st.stop_id.as_str()) { bail!("unknown stop {}", st.stop_id) }
                let time = format!("{}:00", if st.time.len() == 4 { format!("0{}", st.time) } else { st.time.clone() });
                st_rows.push([trip_id.clone(), time.clone(), time, st.stop_id.clone(), (i + 1).to_string(), "1".into()].to_vec());
            }
        }
    }

    let mut stops = vec![vec!["stop_id","stop_name","stop_lat","stop_lon","wheelchair_boarding"].into_iter().map(String::from).collect::<Vec<_>>()];
    for s in &cfg.stops { stops.push(vec![s.stop_id.clone(), s.stop_name.clone(), s.stop_lat.to_string(), s.stop_lon.to_string(), "0".into()]) }

    let dnames = ["monday","tuesday","wednesday","thursday","friday","saturday","sunday"];
    let short = ["mon","tue","wed","thu","fri","sat","sun"];
    let start = cfg.feed_info["feed_start_date"].as_str().unwrap().replace('-', "");
    let end = cfg.feed_info["feed_end_date"].as_str().unwrap().replace('-', "");
    let mut cal = vec![std::iter::once("service_id").chain(dnames).chain(["start_date","end_date"]).map(String::from).collect::<Vec<_>>()];
    for s in &cfg.services {
        let mut r = vec![s.service_id.clone()];
        r.extend(short.iter().map(|d| if s.days.iter().any(|x| x == d) { "1".into() } else { "0".to_string() }));
        r.push(start.clone()); r.push(end.clone());
        cal.push(r);
    }

    let mut feed_info = cfg.feed_info.clone();
    feed_info.insert("feed_start_date".into(), start.into());
    feed_info.insert("feed_end_date".into(), end.into());
    let files: Vec<(&str, String)> = vec![
        ("agency.txt", tbl_kv(&cfg.agency)),
        ("routes.txt", tbl_kv(&cfg.route)),
        ("feed_info.txt", tbl_kv(&feed_info)),
        ("stops.txt", table(&stops)),
        ("calendar.txt", table(&cal)),
        ("trips.txt", table(&trips_rows)),
        ("stop_times.txt", table(&st_rows)),
    ];
    fs::create_dir_all(&out)?;
    let mut zw = zip::ZipWriter::new(fs::File::create(out.join("ecrl-gtfs.zip"))?);
    for (name, body) in &files {
        fs::write(out.join(name), body)?;
        zw.start_file(*name, zip::write::SimpleFileOptions::default())?;
        zw.write_all(body.as_bytes())?;
    }
    zw.finish()?;
    println!("wrote {} trips to {}", trips_rows.len() - 1, out.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_non_increasing() {
        assert!(parse_matrix("stop_id,printed_name,A\ns1,S1,10:00\ns2,S2,09:00\n").is_err());
    }
    #[test]
    fn skips_dashes() {
        let t = parse_matrix("stop_id,printed_name,A\ns1,S1,10:00\ns2,S2,-\ns3,S3,11:00\n").unwrap();
        assert_eq!(t[0].stop_times.len(), 2);
    }
    #[test]
    fn shipped_timetables_valid() {
        for f in ["extracted/20261201-to-kota-bharu.csv", "extracted/20261201-to-gombak.csv"] {
            parse_matrix(&std::fs::read_to_string(f).unwrap()).unwrap();
        }
    }
}
