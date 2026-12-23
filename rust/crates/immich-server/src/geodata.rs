use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::PathBuf;
use std::sync::LazyLock;
use std::time::UNIX_EPOCH;

pub struct City {
    pub id: i64,
    pub name: String,
    pub latitude: f64,
    pub longitude: f64,
    pub country_code: String,
    pub admin1_name: Option<String>,
    pub admin2_name: Option<String>,
    pub population: i64,
}

pub struct Geodata {
    pub cities: Vec<City>,
    pub countries_by_alpha2: HashMap<String, String>,
    grid: HashMap<(i32, i32), Vec<u32>>,
    trigrams: HashMap<String, Vec<u32>>,
    source: &'static str,
}

#[derive(Clone, Debug)]
pub struct ReverseGeocode {
    pub city: Option<String>,
    pub state: Option<String>,
    pub country: Option<String>,
}

#[derive(Clone, Debug, serde::Serialize)]
pub struct Place {
    pub id: i64,
    pub name: String,
    pub latitude: f64,
    pub longitude: f64,
    pub admin1name: Option<String>,
    pub admin2name: Option<String>,
    pub countrycode: String,
}

const GEODATA_MAGIC: &[u8; 8] = b"IMMGEO01";
const GRID_CELL_DEGREES: f64 = 0.25;

fn geodata_dir() -> PathBuf {
    std::env::var("IMMICH_GEODATA_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("geodata"))
}

fn cache_path(dir: &PathBuf) -> PathBuf {
    dir.join(".geodata-index-v1.bin")
}

fn source_files(dir: &PathBuf) -> [PathBuf; 4] {
    [
        dir.join("cities500.txt"),
        dir.join("admin1CodesASCII.txt"),
        dir.join("admin2Codes.txt"),
        dir.join("countryInfo.txt"),
    ]
}

fn cache_is_fresh(dir: &PathBuf) -> bool {
    let cache = cache_path(dir);
    let Ok(cache_meta) = fs::metadata(&cache) else {
        return false;
    };
    let Ok(cache_modified) = cache_meta.modified() else {
        return false;
    };
    let Ok(cache_epoch) = cache_modified.duration_since(UNIX_EPOCH) else {
        return false;
    };
    let mut newest_source = 0u128;
    let mut found_source = false;
    for path in source_files(dir) {
        if let Ok(meta) = fs::metadata(path) {
            if let Ok(modified) = meta.modified() {
                if let Ok(epoch) = modified.duration_since(UNIX_EPOCH) {
                    newest_source = newest_source.max(epoch.as_nanos());
                    found_source = true;
                }
            }
        }
    }
    !found_source || cache_epoch.as_nanos() >= newest_source
}

fn write_u32(writer: &mut impl Write, value: u32) -> Result<(), String> {
    writer
        .write_all(&value.to_le_bytes())
        .map_err(|error| error.to_string())
}

fn write_i64(writer: &mut impl Write, value: i64) -> Result<(), String> {
    writer
        .write_all(&value.to_le_bytes())
        .map_err(|error| error.to_string())
}

fn write_f64(writer: &mut impl Write, value: f64) -> Result<(), String> {
    writer
        .write_all(&value.to_le_bytes())
        .map_err(|error| error.to_string())
}

fn write_string(writer: &mut impl Write, value: &str) -> Result<(), String> {
    write_u32(writer, value.len() as u32)?;
    writer
        .write_all(value.as_bytes())
        .map_err(|error| error.to_string())
}

fn write_optional_string(writer: &mut impl Write, value: Option<&str>) -> Result<(), String> {
    match value {
        Some(value) => {
            writer.write_all(&[1]).map_err(|error| error.to_string())?;
            write_string(writer, value)
        }
        None => writer.write_all(&[0]).map_err(|error| error.to_string()),
    }
}

fn read_u32(reader: &mut impl Read) -> Result<u32, String> {
    let mut bytes = [0u8; 4];
    reader.read_exact(&mut bytes).map_err(|error| error.to_string())?;
    Ok(u32::from_le_bytes(bytes))
}

fn read_i64(reader: &mut impl Read) -> Result<i64, String> {
    let mut bytes = [0u8; 8];
    reader.read_exact(&mut bytes).map_err(|error| error.to_string())?;
    Ok(i64::from_le_bytes(bytes))
}

fn read_f64(reader: &mut impl Read) -> Result<f64, String> {
    let mut bytes = [0u8; 8];
    reader.read_exact(&mut bytes).map_err(|error| error.to_string())?;
    Ok(f64::from_le_bytes(bytes))
}

fn read_string(reader: &mut impl Read) -> Result<String, String> {
    let length = read_u32(reader)? as usize;
    if length > 1_000_000 {
        return Err("Corrupt geodata cache string".to_string());
    }
    let mut bytes = vec![0u8; length];
    reader.read_exact(&mut bytes).map_err(|error| error.to_string())?;
    String::from_utf8(bytes).map_err(|_| "Corrupt geodata cache string".to_string())
}

fn read_optional_string(reader: &mut impl Read) -> Result<Option<String>, String> {
    let mut flag = [0u8; 1];
    reader.read_exact(&mut flag).map_err(|error| error.to_string())?;
    if flag[0] == 0 {
        Ok(None)
    } else {
        Ok(Some(read_string(reader)?))
    }
}

fn save_cache(
    dir: &PathBuf,
    cities: &[City],
    countries_by_alpha2: &HashMap<String, String>,
) -> Result<(), String> {
    fs::create_dir_all(dir).map_err(|error| error.to_string())?;
    let path = cache_path(dir);
    let temp = path.with_extension(format!("bin.tmp.{}", std::process::id()));
    let file = fs::File::create(&temp).map_err(|error| error.to_string())?;
    let mut writer = BufWriter::new(file);
    writer.write_all(GEODATA_MAGIC).map_err(|error| error.to_string())?;
    write_u32(&mut writer, countries_by_alpha2.len() as u32)?;
    for (code, name) in countries_by_alpha2 {
        write_string(&mut writer, code)?;
        write_string(&mut writer, name)?;
    }
    write_u32(&mut writer, cities.len() as u32)?;
    for city in cities {
        write_i64(&mut writer, city.id)?;
        write_string(&mut writer, &city.name)?;
        write_f64(&mut writer, city.latitude)?;
        write_f64(&mut writer, city.longitude)?;
        write_string(&mut writer, &city.country_code)?;
        write_optional_string(&mut writer, city.admin1_name.as_deref())?;
        write_optional_string(&mut writer, city.admin2_name.as_deref())?;
        write_i64(&mut writer, city.population)?;
    }
    writer.flush().map_err(|error| error.to_string())?;
    drop(writer);
    fs::rename(&temp, &path).map_err(|error| error.to_string())
}

fn load_cache_reader(mut reader: impl Read) -> Result<(Vec<City>, HashMap<String, String>), String> {
    let mut magic = [0u8; 8];
    reader.read_exact(&mut magic).map_err(|error| error.to_string())?;
    if &magic != GEODATA_MAGIC {
        return Err("Invalid geodata cache magic".to_string());
    }
    let country_count = read_u32(&mut reader)? as usize;
    if country_count > 1_000_000 {
        return Err("Corrupt geodata country count".to_string());
    }
    let mut countries_by_alpha2 = HashMap::with_capacity(country_count);
    for _ in 0..country_count {
        let code = read_string(&mut reader)?;
        let name = read_string(&mut reader)?;
        countries_by_alpha2.insert(code, name);
    }
    let city_count = read_u32(&mut reader)? as usize;
    if city_count > 10_000_000 {
        return Err("Corrupt geodata city count".to_string());
    }
    let mut cities = Vec::with_capacity(city_count);
    for _ in 0..city_count {
        cities.push(City {
            id: read_i64(&mut reader)?,
            name: read_string(&mut reader)?,
            latitude: read_f64(&mut reader)?,
            longitude: read_f64(&mut reader)?,
            country_code: read_string(&mut reader)?,
            admin1_name: read_optional_string(&mut reader)?,
            admin2_name: read_optional_string(&mut reader)?,
            population: read_i64(&mut reader)?,
        });
    }
    Ok((cities, countries_by_alpha2))
}

fn load_cache(dir: &PathBuf) -> Result<(Vec<City>, HashMap<String, String>), String> {
    let file = fs::File::open(cache_path(dir)).map_err(|error| error.to_string())?;
    load_cache_reader(BufReader::new(file))
}

fn parse_source_contents(
    admin1_content: Option<&str>,
    admin2_content: Option<&str>,
    country_content: Option<&str>,
    cities_content: Option<&str>,
) -> (Vec<City>, HashMap<String, String>) {
    let mut admin1 = HashMap::new();
    if let Some(content) = admin1_content {
        for line in content.lines() {
            let mut fields = line.split('\t');
            if let (Some(code), Some(name)) = (fields.next(), fields.next()) {
                admin1.insert(code.to_string(), name.to_string());
            }
        }
    }
    let mut admin2 = HashMap::new();
    if let Some(content) = admin2_content {
        for line in content.lines() {
            let mut fields = line.split('\t');
            if let (Some(code), Some(name)) = (fields.next(), fields.next()) {
                admin2.insert(code.to_string(), name.to_string());
            }
        }
    }
    let mut countries_by_alpha2 = HashMap::new();
    if let Some(content) = country_content {
        for line in content.lines() {
            if line.starts_with('#') {
                continue;
            }
            let fields: Vec<&str> = line.split('\t').collect();
            if fields.len() > 4 {
                let alpha2 = fields[0];
                let name = fields[4].trim();
                if !name.is_empty() {
                    countries_by_alpha2.insert(alpha2.to_string(), name.to_string());
                }
            }
        }
    }
    let mut cities = Vec::new();
    if let Some(content) = cities_content {
        for line in content.lines() {
            let fields: Vec<&str> = line.split('\t').collect();
            if fields.len() < 15 {
                continue;
            }
            if (fields[7] == "PPLX" && fields[8] != "AU") || fields[7] == "PPLH" {
                continue;
            }
            let Ok(id) = fields[0].parse::<i64>() else {
                continue;
            };
            let Ok(latitude) = fields[4].parse::<f64>() else {
                continue;
            };
            let Ok(longitude) = fields[5].parse::<f64>() else {
                continue;
            };
            let country_code = fields[8].to_string();
            let admin1_key = format!("{}.{}", fields[8], fields[10]);
            let admin2_key = format!("{}.{}.{}", fields[8], fields[10], fields[11]);
            cities.push(City {
                id,
                name: fields[1].to_string(),
                latitude,
                longitude,
                country_code,
                admin1_name: admin1.get(&admin1_key).cloned(),
                admin2_name: admin2.get(&admin2_key).cloned(),
                population: fields[14].parse::<i64>().unwrap_or(0),
            });
        }
    }
    (cities, countries_by_alpha2)
}

fn parse_sources(dir: &PathBuf) -> (Vec<City>, HashMap<String, String>) {
    let admin1 = fs::read_to_string(dir.join("admin1CodesASCII.txt")).ok();
    let admin2 = fs::read_to_string(dir.join("admin2Codes.txt")).ok();
    let country = fs::read_to_string(dir.join("countryInfo.txt")).ok();
    let cities = fs::read_to_string(dir.join("cities500.txt")).ok();
    parse_source_contents(
        admin1.as_deref(),
        admin2.as_deref(),
        country.as_deref(),
        cities.as_deref(),
    )
}

fn embedded_geodata_source(name: &str) -> Option<&'static str> {
    crate::embedded_assets::EMBEDDED_GEODATA_SOURCES
        .iter()
        .find(|(entry_name, _)| *entry_name == name)
        .and_then(|(_, bytes)| std::str::from_utf8(bytes).ok())
}

fn parse_embedded_sources() -> Option<(Vec<City>, HashMap<String, String>)> {
    let admin1 = embedded_geodata_source("admin1CodesASCII.txt");
    let admin2 = embedded_geodata_source("admin2Codes.txt");
    let country = embedded_geodata_source("countryInfo.txt");
    let cities = embedded_geodata_source("cities500.txt");
    if admin1.is_none() && admin2.is_none() && country.is_none() && cities.is_none() {
        return None;
    }
    Some(parse_source_contents(admin1, admin2, country, cities))
}

fn load_embedded_geodata() -> Option<Result<(Vec<City>, HashMap<String, String>), String>> {
    if let Some(bytes) = crate::embedded_assets::EMBEDDED_GEODATA_CACHE {
        return Some(load_cache_reader(std::io::Cursor::new(bytes)));
    }
    parse_embedded_sources().map(Ok)
}

fn grid_key(latitude: f64, longitude: f64) -> (i32, i32) {
    (
        (latitude / GRID_CELL_DEGREES).floor() as i32,
        (longitude / GRID_CELL_DEGREES).floor() as i32,
    )
}

fn normalized_trigrams(value: &str) -> Vec<String> {
    let chars: Vec<char> = normalize(value).chars().collect();
    let mut out = Vec::new();
    if chars.len() < 3 {
        return out;
    }
    for window in chars.windows(3) {
        let trigram: String = window.iter().collect();
        if !out.contains(&trigram) {
            out.push(trigram);
        }
    }
    out
}

impl Geodata {
    fn load() -> Self {
        let dir = geodata_dir();
        let mut source = "filesystem";
        let (cities, countries_by_alpha2) = if cache_is_fresh(&dir) {
            match load_cache(&dir) {
                Ok(cached) => cached,
                Err(error) => {
                    tracing::warn!("Unable to load geodata cache: {error}");
                    if source_files(&dir).iter().any(|path| path.is_file()) {
                        let parsed = parse_sources(&dir);
                        if let Err(error) = save_cache(&dir, &parsed.0, &parsed.1) {
                            tracing::warn!("Unable to save geodata cache: {error}");
                        }
                        parsed
                    } else {
                        source = "embedded";
                        match load_embedded_geodata() {
                            Some(Ok(parsed)) => parsed,
                            Some(Err(error)) => {
                                tracing::warn!("Unable to load embedded geodata: {error}");
                                parse_sources(&dir)
                            }
                            None => parse_sources(&dir),
                        }
                    }
                }
            }
        } else if source_files(&dir).iter().any(|path| path.is_file()) {
            let parsed = parse_sources(&dir);
            if let Err(error) = save_cache(&dir, &parsed.0, &parsed.1) {
                tracing::warn!("Unable to save geodata cache: {error}");
            }
            parsed
        } else {
            source = "embedded";
            match load_embedded_geodata() {
                Some(Ok(parsed)) => parsed,
                Some(Err(error)) => {
                    tracing::warn!("Unable to load embedded geodata: {error}");
                    parse_sources(&dir)
                }
                None => parse_sources(&dir),
            }
        };
        let mut grid: HashMap<(i32, i32), Vec<u32>> = HashMap::new();
        let mut trigrams: HashMap<String, Vec<u32>> = HashMap::new();
        for (index, city) in cities.iter().enumerate() {
            let index = index as u32;
            grid.entry(grid_key(city.latitude, city.longitude))
                .or_default()
                .push(index);
            let mut seen = HashSet::new();
            for trigram in normalized_trigrams(&city.name) {
                if seen.insert(trigram.clone()) {
                    trigrams.entry(trigram).or_default().push(index);
                }
            }
            if let Some(admin2) = &city.admin2_name {
                for trigram in normalized_trigrams(admin2) {
                    if seen.insert(trigram.clone()) {
                        trigrams.entry(trigram).or_default().push(index);
                    }
                }
            }
        }
        Self {
            cities,
            countries_by_alpha2,
            grid,
            trigrams,
            source,
        }
    }

    pub fn stats(&self) -> serde_json::Value {
        serde_json::json!({
            "cities": self.cities.len(),
            "countries": self.countries_by_alpha2.len(),
            "gridCells": self.grid.len(),
            "trigrams": self.trigrams.len(),
            "source": self.source,
            "cacheFile": cache_path(&geodata_dir()).display().to_string(),
        })
    }
}

static GEODATA: LazyLock<Geodata> = LazyLock::new(Geodata::load);

pub fn stats() -> serde_json::Value {
    GEODATA.stats()
}

pub fn reverse_geocode(latitude: f64, longitude: f64) -> Option<ReverseGeocode> {
    if !latitude.is_finite() || !longitude.is_finite() || (latitude == 0.0 && longitude == 0.0) {
        return None;
    }
    let geodata = &*GEODATA;
    let min_lat_cell = ((latitude - 0.3) / GRID_CELL_DEGREES).floor() as i32;
    let max_lat_cell = ((latitude + 0.3) / GRID_CELL_DEGREES).floor() as i32;
    let min_lon_cell = ((longitude - 0.5) / GRID_CELL_DEGREES).floor() as i32;
    let max_lon_cell = ((longitude + 0.5) / GRID_CELL_DEGREES).floor() as i32;
    let mut best: Option<(f64, &City)> = None;
    let mut visited: HashSet<u32> = HashSet::new();
    for lat_cell in min_lat_cell..=max_lat_cell {
        for lon_cell in min_lon_cell..=max_lon_cell {
            let Some(indices) = geodata.grid.get(&(lat_cell, lon_cell)) else {
                continue;
            };
            for index in indices {
                if !visited.insert(*index) {
                    continue;
                }
                let Some(city) = geodata.cities.get(*index as usize) else {
                    continue;
                };
                let dlat = city.latitude - latitude;
                if dlat.abs() > 0.3 {
                    continue;
                }
                let dlon = city.longitude - longitude;
                if dlon.abs() > 0.5 {
                    continue;
                }
                let distance = haversine(latitude, longitude, city.latitude, city.longitude);
                if distance <= 25_000.0 && best.is_none_or(|(current, _)| distance < current) {
                    best = Some((distance, city));
                }
            }
        }
    }
    let (_, city) = best?;
    Some(ReverseGeocode {
        city: Some(city.name.clone()),
        state: city.admin1_name.clone(),
        country: geodata.countries_by_alpha2.get(&city.country_code).cloned(),
    })
}

fn haversine(lat1: f64, lon1: f64, lat2: f64, lon2: f64) -> f64 {
    let radius = 6_371_000.0;
    let p1 = lat1.to_radians();
    let p2 = lat2.to_radians();
    let dp = (lat2 - lat1).to_radians();
    let dl = (lon2 - lon1).to_radians();
    let a = (dp / 2.0).sin().powi(2) + p1.cos() * p2.cos() * (dl / 2.0).sin().powi(2);
    2.0 * radius * a.sqrt().asin()
}

pub fn normalize(value: &str) -> String {
    let mut out = String::new();
    for character in value.chars() {
        let lower = character.to_lowercase().next().unwrap_or(character);
        let mapped = match lower {
            'á' | 'à' | 'â' | 'ä' | 'ã' | 'å' | 'ā' | 'ă' | 'ą' => 'a',
            'é' | 'è' | 'ê' | 'ë' | 'ē' | 'ĕ' | 'ė' | 'ę' | 'ě' => 'e',
            'í' | 'ì' | 'î' | 'ï' | 'ĩ' | 'ī' | 'ĭ' | 'į' | 'ı' => 'i',
            'ó' | 'ò' | 'ô' | 'ö' | 'õ' | 'ø' | 'ō' | 'ŏ' | 'ő' => 'o',
            'ú' | 'ù' | 'û' | 'ü' | 'ũ' | 'ū' | 'ŭ' | 'ů' | 'ű' | 'ų' => 'u',
            'ý' | 'ÿ' | 'ñ' => {
                if lower == 'ñ' {
                    'n'
                } else {
                    'y'
                }
            }
            'ç' | 'ć' | 'č' => 'c',
            'ß' => 's',
            _ => lower,
        };
        out.push(mapped);
    }
    out
}

pub fn search_places(name: &str) -> Vec<Place> {
    let query = normalize(name);
    if query.is_empty() {
        return Vec::new();
    }
    let geodata = &*GEODATA;
    let trigrams = normalized_trigrams(&query);
    let candidate_indices: Vec<usize> = if trigrams.is_empty() {
        (0..geodata.cities.len()).collect()
    } else {
        let mut posting_lists: Vec<&Vec<u32>> = Vec::new();
        for trigram in &trigrams {
            match geodata.trigrams.get(trigram) {
                Some(list) => posting_lists.push(list),
                None => return Vec::new(),
            }
        }
        posting_lists.sort_by_key(|list| list.len());
        let mut candidates: Vec<u32> = posting_lists[0].clone();
        for list in posting_lists.iter().skip(1) {
            let set: HashSet<u32> = list.iter().copied().collect();
            candidates.retain(|index| set.contains(index));
            if candidates.is_empty() {
                break;
            }
        }
        candidates.into_iter().map(|index| index as usize).collect()
    };
    let mut results: Vec<(u8, i64, &City)> = Vec::new();
    for index in candidate_indices {
        let Some(city) = geodata.cities.get(index) else {
            continue;
        };
        let city_name = normalize(&city.name);
        let admin2 = city
            .admin2_name
            .as_deref()
            .map(normalize)
            .unwrap_or_default();
        let admin1 = city
            .admin1_name
            .as_deref()
            .map(normalize)
            .unwrap_or_default();
        let exact_admin2 = admin2 == query;
        let name_contains = city_name.contains(&query);
        let admin2_contains = admin2.contains(&query);
        if !name_contains && !admin2_contains {
            continue;
        }
        let rank = if city_name == query && exact_admin2 {
            0
        } else if exact_admin2 {
            1
        } else if city_name == query {
            2
        } else if name_contains {
            3
        } else if admin2_contains {
            4
        } else {
            let _ = admin1;
            5
        };
        results.push((rank, -city.population, city));
    }
    results.sort_by_key(|(rank, population, _)| (*rank, *population));
    results
        .into_iter()
        .take(50)
        .map(|(_, _, city)| Place {
            id: city.id,
            name: city.name.clone(),
            latitude: city.latitude,
            longitude: city.longitude,
            admin1name: city.admin1_name.clone(),
            admin2name: city.admin2_name.clone(),
            countrycode: city.country_code.clone(),
        })
        .collect()
}

pub fn sort_key(value: &str) -> String {
    normalize(value)
        .chars()
        .filter(|character| character.is_alphanumeric())
        .collect()
}
