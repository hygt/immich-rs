use std::collections::HashMap;
use std::io::Cursor;
use std::path::Path;
use std::sync::LazyLock;

use chrono::{FixedOffset, NaiveDateTime, TimeZone, Utc};
use chrono_tz::Tz;
use rawler::decoders::{RawDecodeParams, RawImage};
use rawler::global_loader;
use rawler::rawsource::RawSource;
use serde_json::{Value, json};
use tzf_rs::DefaultFinder;

#[derive(Clone, Default, Debug)]
pub struct ExtractedMetadata {
    pub make: Option<String>,
    pub model: Option<String>,
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub orientation: Option<String>,
    pub date_time_original: Option<String>,
    pub time_zone: Option<String>,
    pub file_created_at: Option<String>,
    pub local_date_time: Option<String>,
    pub lens_model: Option<String>,
    pub f_number: Option<f64>,
    pub focal_length: Option<f64>,
    pub iso: Option<i64>,
    pub latitude: Option<f64>,
    pub longitude: Option<f64>,
    pub city: Option<String>,
    pub state: Option<String>,
    pub country: Option<String>,
    pub description: String,
    pub exposure_time: Option<String>,
    pub rating: Option<i64>,
    pub colorspace: Option<String>,
    pub bits_per_sample: Option<i64>,
    pub profile_description: Option<String>,
    pub projection_type: Option<String>,
    pub live_photo_cid: Option<String>,
    pub auto_stack_id: Option<String>,
    pub fps: Option<f64>,
    pub duration: Option<i64>,
    pub keyframes: Option<VideoKeyframes>,
    pub motion_video: Option<Vec<u8>>,
}

#[derive(Clone, Debug)]
pub struct VideoKeyframes {
    pub pts: Vec<i64>,
    pub acc_duration: Vec<i64>,
    pub own_duration: Vec<i64>,
    pub total_duration: i64,
    pub packet_count: i64,
    pub output_frames: i64,
}

#[derive(Clone)]
struct Entry<'a> {
    typ: u16,
    count: u32,
    data: &'a [u8],
    little: bool,
}

impl Entry<'_> {
    fn as_string(&self) -> Option<String> {
        let bytes = match self.typ {
            2 | 7 => self.data,
            _ => return None,
        };
        let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
        let value = String::from_utf8_lossy(&bytes[..end]).trim().to_string();
        if value.is_empty() { None } else { Some(value) }
    }

    fn integers(&self) -> Vec<i64> {
        let component = type_size(self.typ);
        if component == 0 {
            return Vec::new();
        }
        let count = (self.data.len() / component).min(self.count as usize);
        (0..count)
            .filter_map(|index| {
                let offset = index * component;
                let bytes = self.data.get(offset..offset + component)?;
                let value = match self.typ {
                    1 => i64::from(bytes[0]),
                    3 => {
                        let arr: [u8; 2] = bytes.try_into().ok()?;
                        i64::from(if self.little {
                            u16::from_le_bytes(arr)
                        } else {
                            u16::from_be_bytes(arr)
                        })
                    }
                    4 => {
                        let arr: [u8; 4] = bytes.try_into().ok()?;
                        i64::from(if self.little {
                            u32::from_le_bytes(arr)
                        } else {
                            u32::from_be_bytes(arr)
                        })
                    }
                    6 => i64::from(bytes[0] as i8),
                    8 => {
                        let arr: [u8; 2] = bytes.try_into().ok()?;
                        i64::from(if self.little {
                            i16::from_le_bytes(arr)
                        } else {
                            i16::from_be_bytes(arr)
                        })
                    }
                    9 => {
                        let arr: [u8; 4] = bytes.try_into().ok()?;
                        i64::from(if self.little {
                            i32::from_le_bytes(arr)
                        } else {
                            i32::from_be_bytes(arr)
                        })
                    }
                    13 => {
                        let arr: [u8; 4] = bytes.try_into().ok()?;
                        i64::try_from(if self.little {
                            u32::from_le_bytes(arr)
                        } else {
                            u32::from_be_bytes(arr)
                        })
                        .ok()?
                    }
                    _ => return None,
                };
                Some(value)
            })
            .collect()
    }

    fn as_i64(&self) -> Option<i64> {
        self.integers().first().copied()
    }

    fn as_f64(&self) -> Option<f64> {
        match self.typ {
            5 => {
                let bytes: [u8; 8] = self.data.get(0..8)?.try_into().ok()?;
                let (a, b) = if self.little {
                    (
                        u32::from_le_bytes(bytes[0..4].try_into().ok()?),
                        u32::from_le_bytes(bytes[4..8].try_into().ok()?),
                    )
                } else {
                    (
                        u32::from_be_bytes(bytes[0..4].try_into().ok()?),
                        u32::from_be_bytes(bytes[4..8].try_into().ok()?),
                    )
                };
                (b != 0).then(|| f64::from(a) / f64::from(b))
            }
            10 => {
                let bytes: [u8; 8] = self.data.get(0..8)?.try_into().ok()?;
                let (a, b) = if self.little {
                    (
                        i32::from_le_bytes(bytes[0..4].try_into().ok()?),
                        i32::from_le_bytes(bytes[4..8].try_into().ok()?),
                    )
                } else {
                    (
                        i32::from_be_bytes(bytes[0..4].try_into().ok()?),
                        i32::from_be_bytes(bytes[4..8].try_into().ok()?),
                    )
                };
                (b != 0).then(|| f64::from(a) / f64::from(b))
            }
            11 => {
                let bytes: [u8; 4] = self.data.get(0..4)?.try_into().ok()?;
                Some(f64::from(if self.little {
                    f32::from_le_bytes(bytes)
                } else {
                    f32::from_be_bytes(bytes)
                }))
            }
            12 => {
                let bytes: [u8; 8] = self.data.get(0..8)?.try_into().ok()?;
                Some(if self.little {
                    f64::from_le_bytes(bytes)
                } else {
                    f64::from_be_bytes(bytes)
                })
            }
            _ => self.as_i64().map(|value| value as f64),
        }
    }

    fn rationals(&self) -> Vec<f64> {
        if !matches!(self.typ, 5 | 10) {
            return Vec::new();
        }
        let count = (self.data.len() / 8).min(self.count as usize);
        let mut values = Vec::new();
        for index in 0..count {
            let Some(bytes) = self.data.get(index * 8..index * 8 + 8) else {
                break;
            };
            let arr: [u8; 8] = match bytes.try_into() {
                Ok(arr) => arr,
                Err(_) => break,
            };
            let value = if self.typ == 5 {
                let a = if self.little {
                    u32::from_le_bytes(arr[0..4].try_into().unwrap())
                } else {
                    u32::from_be_bytes(arr[0..4].try_into().unwrap())
                };
                let b = if self.little {
                    u32::from_le_bytes(arr[4..8].try_into().unwrap())
                } else {
                    u32::from_be_bytes(arr[4..8].try_into().unwrap())
                };
                (b != 0).then(|| f64::from(a) / f64::from(b))
            } else {
                let a = if self.little {
                    i32::from_le_bytes(arr[0..4].try_into().unwrap())
                } else {
                    i32::from_be_bytes(arr[0..4].try_into().unwrap())
                };
                let b = if self.little {
                    i32::from_le_bytes(arr[4..8].try_into().unwrap())
                } else {
                    i32::from_be_bytes(arr[4..8].try_into().unwrap())
                };
                (b != 0).then(|| f64::from(a) / f64::from(b))
            };
            if let Some(value) = value {
                values.push(value);
            }
        }
        values
    }

    fn rational_pair(&self) -> Option<(u32, u32)> {
        if self.typ != 5 {
            return None;
        }
        let bytes: [u8; 8] = self.data.get(0..8)?.try_into().ok()?;
        let (a, b) = if self.little {
            (
                u32::from_le_bytes(bytes[0..4].try_into().ok()?),
                u32::from_le_bytes(bytes[4..8].try_into().ok()?),
            )
        } else {
            (
                u32::from_be_bytes(bytes[0..4].try_into().ok()?),
                u32::from_be_bytes(bytes[4..8].try_into().ok()?),
            )
        };
        Some((a, b))
    }
}

fn type_size(typ: u16) -> usize {
    match typ {
        1 | 2 | 6 | 7 => 1,
        3 | 8 => 2,
        4 | 9 | 11 | 13 => 4,
        5 | 10 | 12 => 8,
        _ => 0,
    }
}

struct Tiff<'a> {
    data: &'a [u8],
    base: usize,
    little: bool,
}

impl<'a> Tiff<'a> {
    fn new(data: &'a [u8], base: usize) -> Option<Self> {
        let header = data.get(base..base + 8)?;
        let little = match &header[0..2] {
            b"II" => true,
            b"MM" => false,
            _ => return None,
        };
        let magic = if little {
            u16::from_le_bytes([header[2], header[3]])
        } else {
            u16::from_be_bytes([header[2], header[3]])
        };
        if magic != 42 && !(little && header[2..4] == *b"U\0") {
            return None;
        }
        Some(Self { data, base, little })
    }

    fn u16_at(&self, absolute: usize) -> Option<u16> {
        let arr: [u8; 2] = self.data.get(absolute..absolute + 2)?.try_into().ok()?;
        Some(if self.little {
            u16::from_le_bytes(arr)
        } else {
            u16::from_be_bytes(arr)
        })
    }

    fn u32_at(&self, absolute: usize) -> Option<u32> {
        let arr: [u8; 4] = self.data.get(absolute..absolute + 4)?.try_into().ok()?;
        Some(if self.little {
            u32::from_le_bytes(arr)
        } else {
            u32::from_be_bytes(arr)
        })
    }

    fn parse_ifd(&self, offset: u32) -> Option<HashMap<u16, Entry<'a>>> {
        let start = self.base.checked_add(offset as usize)?;
        let count = self.u16_at(start)? as usize;
        let mut map = HashMap::new();
        for index in 0..count.min(1024) {
            let pos = start + 2 + index * 12;
            if pos + 12 > self.data.len() {
                break;
            }
            let Some(tag) = self.u16_at(pos) else {
                break;
            };
            let Some(typ) = self.u16_at(pos + 2) else {
                break;
            };
            let Some(count) = self.u32_at(pos + 4) else {
                break;
            };
            let size = type_size(typ).saturating_mul(count as usize);
            if size == 0 {
                continue;
            }
            let data_start = if size <= 4 {
                pos + 8
            } else {
                let Some(ptr) = self.u32_at(pos + 8) else {
                    continue;
                };
                match self.base.checked_add(ptr as usize) {
                    Some(value) => value,
                    None => continue,
                }
            };
            let Some(data) = self.data.get(data_start..data_start + size) else {
                continue;
            };
            map.insert(
                tag,
                Entry {
                    typ,
                    count,
                    data,
                    little: self.little,
                },
            );
        }
        Some(map)
    }
}

fn parse_tiff_metadata(bytes: &[u8], base: usize, out: &mut ExtractedMetadata) {
    let Some(tiff) = Tiff::new(bytes, base) else {
        return;
    };
    let Some(ifd0_offset) = tiff.u32_at(base + 4) else {
        return;
    };
    let ifd0 = tiff.parse_ifd(ifd0_offset).unwrap_or_default();
    let exif_offset = ifd0
        .get(&0x8769)
        .and_then(|entry| entry.as_i64())
        .map(|value| value as u32);
    let gps_offset = ifd0
        .get(&0x8825)
        .and_then(|entry| entry.as_i64())
        .map(|value| value as u32);
    let exif = exif_offset
        .and_then(|offset| tiff.parse_ifd(offset))
        .unwrap_or_default();

    if let Some(value) = ifd0.get(&0x010f).and_then(Entry::as_string) {
        out.make = Some(value);
    }
    if let Some(value) = ifd0.get(&0x0110).and_then(Entry::as_string) {
        out.model = Some(value);
    }
    if let Some(value) = ifd0.get(&0x010e).and_then(Entry::as_string) {
        out.description = value;
    }
    if let Some(value) = ifd0.get(&0x0112).and_then(Entry::as_i64) {
        out.orientation = Some(value.to_string());
    }
    if let Some(value) = ifd0.get(&0x4746).and_then(Entry::as_i64) {
        if (1..=5).contains(&value) {
            out.rating = Some(value);
        }
    }
    if let Some(value) = ifd0.get(&0x0102).and_then(Entry::as_i64) {
        out.bits_per_sample = Some(value);
    }
    let mut image_width = ifd0.get(&0x0100).and_then(Entry::as_i64);
    let mut image_height = ifd0.get(&0x0101).and_then(Entry::as_i64);
    if let Some(value) = exif.get(&0xa002).and_then(Entry::as_i64) {
        image_width = Some(value);
    }
    if let Some(value) = exif.get(&0xa003).and_then(Entry::as_i64) {
        image_height = Some(value);
    }
    if out.width.is_none() {
        out.width = image_width;
    }
    if out.height.is_none() {
        out.height = image_height;
    }

    let raw_date = exif
        .get(&0x9003)
        .and_then(Entry::as_string)
        .or_else(|| exif.get(&0x9004).and_then(Entry::as_string))
        .or_else(|| ifd0.get(&0x0132).and_then(Entry::as_string));
    let subsec = exif
        .get(&0x9291)
        .and_then(Entry::as_string)
        .or_else(|| exif.get(&0x9292).and_then(Entry::as_string))
        .or_else(|| exif.get(&0x9290).and_then(Entry::as_string));
    if let Some(value) = exif.get(&0x9011).or_else(|| exif.get(&0x9010)) {
        if let Some(offset) = value.as_string().as_deref().and_then(parse_offset_minutes) {
            out.time_zone = Some(format_offset(offset));
        }
    }
    if let Some(value) = exif.get(&0x829d).and_then(Entry::as_f64) {
        out.f_number = Some(value);
    }
    if let Some(value) = exif.get(&0x920a).and_then(Entry::as_f64) {
        out.focal_length = Some(value);
    }
    if let Some(entry) = exif.get(&0x829a) {
        if let Some((numerator, denominator)) = entry.rational_pair() {
            if numerator > 0 && denominator > 0 {
                out.exposure_time = Some(format_exposure(numerator, denominator));
            }
        }
    }
    if let Some(value) = exif
        .get(&0x8832)
        .or_else(|| exif.get(&0x8827))
        .and_then(Entry::as_i64)
    {
        out.iso = Some(value);
    }
    if out.iso.is_none() {
        if let Some(value) = ifd0.get(&0x0017).and_then(Entry::as_i64) {
            out.iso = Some(value);
        }
    }
    if let Some(value) = exif.get(&0xa434).and_then(Entry::as_string) {
        out.lens_model = Some(value);
    }
    if let Some(value) = exif.get(&0xa001).and_then(Entry::as_i64) {
        out.colorspace = Some(value.to_string());
    }
    let mut gps_date_time: Option<NaiveDateTime> = None;
    if let Some(gps_offset) = gps_offset {
        if let Some(gps) = tiff.parse_ifd(gps_offset) {
            let lat_ref = gps.get(&1).and_then(Entry::as_string);
            let lat = gps
                .get(&2)
                .map(|entry| entry.rationals())
                .and_then(|values| dms_to_decimal(&values));
            let lon_ref = gps.get(&3).and_then(Entry::as_string);
            let lon = gps
                .get(&4)
                .map(|entry| entry.rationals())
                .and_then(|values| dms_to_decimal(&values));
            if let (Some(mut lat), Some(mut lon)) = (lat, lon) {
                lat = if lat_ref
                    .as_deref()
                    .is_some_and(|value| value.eq_ignore_ascii_case("S"))
                {
                    -lat.abs()
                } else {
                    lat.abs()
                };
                lon = if lon_ref
                    .as_deref()
                    .is_some_and(|value| value.eq_ignore_ascii_case("W"))
                {
                    -lon.abs()
                } else {
                    lon.abs()
                };
                if lat != 0.0 || lon != 0.0 {
                    out.latitude = Some(lat);
                    out.longitude = Some(lon);
                }
            }
            if let (Some(date_stamp), Some(time_stamp)) = (
                gps.get(&29).and_then(Entry::as_string),
                gps.get(&7).map(Entry::rationals),
            ) {
                let date_text = date_stamp
                    .trim()
                    .trim_end_matches('\0')
                    .replacen(':', "-", 2);
                let date = chrono::NaiveDate::parse_from_str(&date_text, "%Y-%m-%d").ok();
                if time_stamp.len() >= 3 {
                    let hour = time_stamp[0].floor() as u32;
                    let minute = time_stamp[1].floor() as u32;
                    let second = time_stamp[2].floor() as u32;
                    if let Some(date) = date {
                        gps_date_time = date.and_hms_opt(hour, minute, second);
                    }
                }
            }
        }
    }
    let parsed_date = raw_date.as_deref().and_then(parse_exif_date);
    if let Some(entry) = exif.get(&0x927c) {
        parse_maker_note(entry.data, &out.make, &mut out.time_zone);
        let maker_offset = entry.data.as_ptr() as usize - bytes.as_ptr() as usize;
        parse_sony_metadata(bytes, maker_offset, parsed_date, out);
    }
    if let Some(date) = parsed_date {
        let millis = subsec.as_deref().map(parse_subsec_millis).unwrap_or(0);
        let naive = date + chrono::Duration::milliseconds(millis);
        apply_dates(out, naive);
    } else if let Some(naive) = gps_date_time {
        apply_utc_dates(out, chrono::DateTime::<Utc>::from_naive_utc_and_offset(naive, Utc));
    }
}

fn parse_maker_note(maker: &[u8], make: &Option<String>, time_zone: &mut Option<String>) {
    let make_upper = make.as_deref().unwrap_or("").to_ascii_uppercase();
    if !make_upper.contains("NIKON") || !maker.starts_with(b"Nikon\0") || maker.len() <= 18 {
        return;
    }
    let Some(tiff) = Tiff::new(maker, 10) else {
        return;
    };
    let Some(offset) = tiff.u32_at(14) else {
        return;
    };
    let Some(ifd) = tiff.parse_ifd(offset) else {
        return;
    };
    if let Some(entry) = ifd.get(&0x0024) {
        if entry.data.len() >= 4 {
            let tz = i16::from_be_bytes([entry.data[0], entry.data[1]]);
            let dst = entry.data[2];
            let total = i32::from(tz) + if dst != 0 { 60 } else { 0 };
            *time_zone = Some(format_offset(total));
        }
    }
}

fn sony_decipher(data: &[u8]) -> Vec<u8> {
    let mut inverse = [0u8; 256];
    for (index, value) in inverse.iter_mut().enumerate() {
        *value = index as u8;
    }
    for value in 2u32..=247 {
        let enciphered = (value * value * value) % 249;
        inverse[enciphered as usize] = value as u8;
    }
    data.iter().map(|byte| inverse[*byte as usize]).collect()
}

fn parse_sony_metadata(
    bytes: &[u8],
    maker_offset: usize,
    local_date: Option<NaiveDateTime>,
    out: &mut ExtractedMetadata,
) {
    if maker_offset + 2 > bytes.len() {
        return;
    }
    let make_upper = out.make.as_deref().unwrap_or("").to_ascii_uppercase();
    if !make_upper.contains("SONY") {
        return;
    }
    let count = u16::from_le_bytes([bytes[maker_offset], bytes[maker_offset + 1]]) as usize;
    for index in 0..count.min(512) {
        let pos = maker_offset + 2 + index * 12;
        if pos + 12 > bytes.len() {
            break;
        }
        let tag = u16::from_le_bytes([bytes[pos], bytes[pos + 1]]);
        let typ = u16::from_le_bytes([bytes[pos + 2], bytes[pos + 3]]);
        let count = u32::from_le_bytes([
            bytes[pos + 4],
            bytes[pos + 5],
            bytes[pos + 6],
            bytes[pos + 7],
        ]);
        let offset = u32::from_le_bytes([
            bytes[pos + 8],
            bytes[pos + 9],
            bytes[pos + 10],
            bytes[pos + 11],
        ]) as usize;
        if typ != 7 || offset + count as usize > bytes.len() {
            continue;
        }
        let data = sony_decipher(&bytes[offset..offset + count as usize]);
        if tag == 0x9405 && data.len() >= 0x42 {
            let width = u16::from_le_bytes([data[0x3e], data[0x3f]]) as i64;
            let height = u16::from_le_bytes([data[0x40], data[0x41]]) as i64;
            if width > 0 && height > 0 {
                out.width = Some(width);
                out.height = Some(height);
            }
        } else if tag == 0x9050 && data.len() >= 0x57 {
            if data[0x51] > 0 {
                let year = 2000 + i32::from(data[0x51]);
                let month = u32::from(data[0x52]);
                let day = u32::from(data[0x53]);
                let hour = u32::from(data[0x54]);
                let minute = u32::from(data[0x55]);
                let second = u32::from(data[0x56]);
                if let Some(local) = local_date {
                    let utc_date = chrono::NaiveDate::from_ymd_opt(year, month, day)
                        .and_then(|date| date.and_hms_opt(hour, minute, second));
                    if let Some(utc_date) = utc_date {
                        let diff_seconds = (local - utc_date).num_seconds();
                        if diff_seconds.abs() < 15 * 3600 {
                            let minutes = ((diff_seconds as f64) / 60.0).round() as i32;
                            if minutes.abs() <= 14 * 60 {
                                out.time_zone = Some(format_offset(minutes));
                            }
                        }
                    }
                }
            }
        }
    }
}

fn parse_offset_minutes(value: &str) -> Option<i32> {
    let value = value.trim();
    let sign = match value.chars().next()? {
        '+' => 1,
        '-' => -1,
        _ => return None,
    };
    let rest = &value[1..];
    let mut parts = rest.split(':');
    let hours: i32 = parts.next()?.parse().ok()?;
    let minutes: i32 = parts.next().unwrap_or("0").parse().ok()?;
    Some(sign * (hours * 60 + minutes))
}

fn format_offset(minutes: i32) -> String {
    let sign = if minutes < 0 { '-' } else { '+' };
    let absolute = minutes.abs();
    let hours = absolute / 60;
    let mins = absolute % 60;
    if mins == 0 {
        format!("UTC{sign}{hours}")
    } else {
        format!("UTC{sign}{hours}:{mins:02}")
    }
}

fn parse_subsec_millis(value: &str) -> i64 {
    let digits: String = value.chars().filter(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        return 0;
    }
    let padded = format!("{digits:0<3}");
    padded[..3].parse::<i64>().unwrap_or(0)
}

fn parse_exif_date(value: &str) -> Option<NaiveDateTime> {
    let trimmed = value.trim().trim_end_matches('\0');
    let normalized = trimmed.replacen(['-', '/'], ":", 2);
    NaiveDateTime::parse_from_str(&normalized, "%Y:%m:%d %H:%M:%S").ok()
}

fn resolve_geo_timezone(out: &mut ExtractedMetadata) {
    if out.time_zone.is_none() {
        if let (Some(lat), Some(lon)) = (out.latitude, out.longitude) {
            if lat != 0.0 || lon != 0.0 {
                let name = geo_timezone(lat, lon);
                if !name.is_empty() {
                    out.time_zone = Some(name);
                }
            }
        }
    }
}

fn apply_utc_dates(out: &mut ExtractedMetadata, utc: chrono::DateTime<Utc>) {
    if out.file_created_at.is_some() {
        return;
    }
    resolve_geo_timezone(out);
    let local = if let Some(minutes) = out
        .time_zone
        .as_deref()
        .and_then(|value| value.strip_prefix("UTC"))
        .and_then(parse_offset_minutes)
    {
        FixedOffset::east_opt(minutes * 60)
            .map(|offset| offset.from_utc_datetime(&utc.naive_utc()).naive_local())
    } else if let Some(name) = out.time_zone.as_deref() {
        name.parse::<Tz>()
            .ok()
            .map(|tz| tz.from_utc_datetime(&utc.naive_utc()).naive_local())
    } else {
        Some(utc.naive_utc())
    }
    .unwrap_or_else(|| utc.naive_utc());
    out.date_time_original = Some(format_exif_datetime(utc));
    out.file_created_at = Some(utc.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string());
    out.local_date_time = Some(local.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string());
}

fn apply_dates(out: &mut ExtractedMetadata, naive: NaiveDateTime) {
    if out.file_created_at.is_some() {
        return;
    }
    resolve_geo_timezone(out);
    let zone = out.time_zone.clone();
    let utc = if let Some(minutes) = zone
        .as_deref()
        .and_then(|value| value.strip_prefix("UTC"))
        .and_then(parse_offset_minutes)
    {
        FixedOffset::east_opt(minutes * 60)
            .and_then(|offset| offset.from_local_datetime(&naive).single())
            .map(|dt| dt.with_timezone(&Utc))
    } else if let Some(name) = zone.as_deref() {
        name.parse::<Tz>()
            .ok()
            .and_then(|tz| tz.from_local_datetime(&naive).earliest())
            .map(|dt| dt.with_timezone(&Utc))
    } else {
        Some(Utc.from_utc_datetime(&naive))
    };
    let Some(utc) = utc else {
        return;
    };
    out.date_time_original = Some(format_exif_datetime(utc));
    out.file_created_at = Some(utc.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string());
    out.local_date_time = Some(naive.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string());
}

static FINDER: LazyLock<DefaultFinder> = LazyLock::new(DefaultFinder::new);

fn geo_timezone(lat: f64, lon: f64) -> String {
    if !lat.is_finite() || !lon.is_finite() {
        return String::new();
    }
    FINDER.get_tz_name(lon, lat).to_string()
}

fn format_exif_datetime(utc: chrono::DateTime<Utc>) -> String {
    let millis = utc.timestamp_subsec_millis();
    if millis == 0 {
        utc.format("%Y-%m-%dT%H:%M:%S+00:00").to_string()
    } else {
        let fraction = format!("{millis:03}");
        let trimmed = fraction.trim_end_matches('0');
        format!("{}.{}+00:00", utc.format("%Y-%m-%dT%H:%M:%S"), trimmed)
    }
}

fn parse_iso_datetime(value: &str) -> Option<chrono::DateTime<Utc>> {
    chrono::DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|value| value.with_timezone(&Utc))
}

fn format_exposure(numerator: u32, denominator: u32) -> String {
    let gcd = gcd(numerator, denominator);
    let a = numerator / gcd;
    let b = denominator / gcd;
    if a == 1 {
        format!("1/{b}")
    } else {
        format_decimal(f64::from(a) / f64::from(b))
    }
}

fn gcd(mut a: u32, mut b: u32) -> u32 {
    while b != 0 {
        let t = b;
        b = a % b;
        a = t;
    }
    a.max(1)
}

fn format_decimal(value: f64) -> String {
    if value.fract() == 0.0 {
        format!("{}", value as i64)
    } else {
        let mut text = format!("{value:.10}");
        while text.contains('.') && text.ends_with('0') {
            text.pop();
        }
        if text.ends_with('.') {
            text.pop();
        }
        text
    }
}

fn dms_to_decimal(values: &[f64]) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    let degrees = values[0];
    let minutes = values.get(1).copied().unwrap_or(0.0);
    let seconds = values.get(2).copied().unwrap_or(0.0);
    Some(degrees + minutes / 60.0 + seconds / 3600.0)
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn parse_jpeg_exif(bytes: &[u8], out: &mut ExtractedMetadata) {
    let mut index = 2usize;
    while index + 4 <= bytes.len() {
        if bytes[index] != 0xFF {
            index += 1;
            continue;
        }
        let marker = bytes[index + 1];
        if marker == 0xD8 || marker == 0x01 || (0xD0..=0xD7).contains(&marker) {
            index += 2;
            continue;
        }
        if marker == 0xD9 || marker == 0xDA {
            break;
        }
        let length = u16::from_be_bytes([bytes[index + 2], bytes[index + 3]]) as usize;
        if length < 2 || index + 2 + length > bytes.len() {
            break;
        }
        let payload_start = index + 4;
        let payload_end = index + 2 + length;
        let payload = &bytes[payload_start..payload_end];
        if marker == 0xE1 && payload.starts_with(b"Exif\0\0") {
            parse_tiff_metadata(bytes, payload_start + 6, out);
        }
        index = payload_end;
    }
}

fn parse_webp_exif(bytes: &[u8], out: &mut ExtractedMetadata) {
    let mut offset = 12usize;
    while offset + 8 <= bytes.len() {
        let chunk_type = &bytes[offset..offset + 4];
        let size = u32::from_le_bytes([
            bytes[offset + 4],
            bytes[offset + 5],
            bytes[offset + 6],
            bytes[offset + 7],
        ]) as usize;
        let data_start = offset + 8;
        let Some(data) = bytes.get(data_start..data_start + size) else {
            break;
        };
        if chunk_type == b"EXIF" {
            if data.starts_with(b"Exif\0\0") {
                parse_tiff_metadata(bytes, data_start + 6, out);
            } else {
                parse_tiff_metadata(bytes, data_start, out);
            }
        }
        offset = data_start + size + (size & 1);
    }
}

fn parse_heic_exif(bytes: &[u8], out: &mut ExtractedMetadata) {
    let mut start = 0usize;
    while let Some(relative) = find_subslice(&bytes[start..], b"Exif\0\0") {
        let position = start + relative + 6;
        let limit = (position + 24).min(bytes.len());
        let mut found = None;
        for candidate in position..limit {
            if bytes[candidate..].starts_with(b"II*\0")
                || bytes[candidate..].starts_with(b"MM\0*")
                || bytes[candidate..].starts_with(b"IIU\0")
            {
                found = Some(candidate);
                break;
            }
        }
        if let Some(candidate) = found {
            let mut candidate_out = out.clone();
            parse_tiff_metadata(bytes, candidate, &mut candidate_out);
            if candidate_out.make.is_some() || candidate_out.date_time_original.is_some() {
                *out = candidate_out;
                break;
            }
        }
        start = position;
    }
}

fn parse_ispe_dimensions(bytes: &[u8]) -> Option<(i64, i64)> {
    let mut best: Option<(i64, i64)> = None;
    let mut index = 0usize;
    while index + 16 <= bytes.len() {
        if &bytes[index..index + 4] == b"ispe" {
            let width = u32::from_be_bytes(bytes[index + 8..index + 12].try_into().ok()?) as i64;
            let height = u32::from_be_bytes(bytes[index + 12..index + 16].try_into().ok()?) as i64;
            if width > 0 && height > 0 {
                let area = width * height;
                if best.is_none_or(|(w, h)| area > w * h) {
                    best = Some((width, height));
                }
            }
            index += 16;
        } else {
            index += 1;
        }
    }
    best
}

fn parse_motion_video(bytes: &[u8]) -> Option<Vec<u8>> {
    let mut search = 4usize;
    while search + 4 <= bytes.len() {
        let relative = find_subslice(&bytes[search..], b"ftyp")?;
        let ftyp = search + relative;
        let start = ftyp - 4;
        search = ftyp + 4;
        if start == 0 {
            continue;
        }
        let Some(size) = read_u32_be(bytes, start) else {
            continue;
        };
        if !(8..=128).contains(&size) || start + size as usize > bytes.len() {
            continue;
        }
        let brand = &bytes[ftyp + 4..start + size as usize];
        let mp4 = [
            b"mp42".as_slice(),
            b"isom",
            b"qt  ",
            b"mp41",
            b"M4V ",
            b"3gp4",
            b"3gp5",
        ]
        .iter()
        .any(|candidate| {
            brand
                .windows(candidate.len())
                .any(|window| window == *candidate)
        });
        if !mp4 {
            continue;
        }
        let mut pos = start;
        let mut end = start;
        let mut saw_moov = false;
        let mut saw_mdat = false;
        while pos + 8 <= bytes.len() {
            let Some(raw_size) = read_u32_be(bytes, pos) else {
                break;
            };
            let typ = &bytes[pos + 4..pos + 8];
            let (header, size) = if raw_size == 1 {
                if pos + 16 > bytes.len() {
                    break;
                }
                let Some(large) = read_u64_be(bytes, pos + 8) else {
                    break;
                };
                (16usize, large as usize)
            } else if raw_size == 0 {
                (8usize, bytes.len() - pos)
            } else {
                (8usize, raw_size as usize)
            };
            if size < header || pos + size > bytes.len() {
                break;
            }
            let allowed = matches!(
                typ,
                b"ftyp"
                    | b"moov"
                    | b"mdat"
                    | b"free"
                    | b"wide"
                    | b"skip"
                    | b"uuid"
                    | b"meta"
                    | b"styp"
                    | b"sidx"
                    | b"moof"
                    | b"mfra"
            );
            if !allowed {
                break;
            }
            if typ == b"moov" {
                saw_moov = true;
            }
            if typ == b"mdat" {
                saw_mdat = true;
            }
            pos += size;
            end = pos;
            if saw_moov && saw_mdat {
                break;
            }
        }
        if saw_moov && saw_mdat && end > start + 1024 {
            return Some(bytes[start..end].to_vec());
        }
    }
    None
}

fn read_u32_be(bytes: &[u8], position: usize) -> Option<u32> {
    Some(u32::from_be_bytes(
        bytes.get(position..position + 4)?.try_into().ok()?,
    ))
}

fn read_u64_be(bytes: &[u8], position: usize) -> Option<u64> {
    Some(u64::from_be_bytes(
        bytes.get(position..position + 8)?.try_into().ok()?,
    ))
}

fn probe_video(path: &Path) -> Option<(Option<i64>, Option<i64>, Option<i64>, Option<f64>)> {
    if let Ok(output) = std::process::Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=width,height,r_frame_rate,duration:format=duration",
            "-of",
            "json",
        ])
        .arg(path)
        .output()
    {
        if output.status.success() {
            if let Ok(value) = serde_json::from_slice::<Value>(&output.stdout) {
                let stream = value.pointer("/streams/0");
                let width = stream
                    .and_then(|value| value.get("width"))
                    .and_then(Value::as_i64);
                let height = stream
                    .and_then(|value| value.get("height"))
                    .and_then(Value::as_i64);
                let fps = stream
                    .and_then(|value| value.get("r_frame_rate"))
                    .and_then(Value::as_str)
                    .and_then(parse_ratio);
                let duration = stream
                    .and_then(|value| value.get("duration"))
                    .and_then(|value| {
                        value
                            .as_str()
                            .and_then(|text| text.parse::<f64>().ok())
                            .or_else(|| value.as_f64())
                    })
                    .or_else(|| {
                        value.pointer("/format/duration").and_then(|value| {
                            value
                                .as_str()
                                .and_then(|text| text.parse::<f64>().ok())
                                .or_else(|| value.as_f64())
                        })
                    })
                    .map(|seconds| (seconds * 1000.0).round() as i64);
                if width.is_some() || height.is_some() || duration.is_some() {
                    return Some((width, height, duration, fps));
                }
            }
        }
    }
    if let Ok(track) = nom_exif::read_track(path) {
        let width = track
            .get(nom_exif::TrackInfoTag::Width)
            .and_then(|value| value.try_as_integer());
        let height = track
            .get(nom_exif::TrackInfoTag::Height)
            .and_then(|value| value.try_as_integer());
        let duration = track
            .get(nom_exif::TrackInfoTag::DurationMs)
            .and_then(|value| value.try_as_integer());
        if width.is_some() || height.is_some() || duration.is_some() {
            return Some((width, height, duration, None));
        }
    }
    None
}

fn parse_ratio(value: &str) -> Option<f64> {
    if let Some((numerator, denominator)) = value.split_once('/') {
        let a = numerator.parse::<f64>().ok()?;
        let b = denominator.parse::<f64>().ok()?;
        if b == 0.0 {
            return None;
        }
        return Some(a / b);
    }
    value.parse::<f64>().ok()
}

fn extract_xmp_rating(bytes: &[u8]) -> Option<i64> {
    let content = String::from_utf8_lossy(bytes);
    for pattern in ["xmp:Rating=\"", "xmp:Rating='", "xmp:Rating>", "Rating=\""] {
        if let Some(index) = content.find(pattern) {
            let rest = content[index + pattern.len()..].trim_start();
            let end = rest
                .find(|c: char| !c.is_ascii_digit() && c != '-')
                .unwrap_or(rest.len());
            if let Ok(value) = rest[..end].parse::<i64>() {
                if (1..=5).contains(&value) {
                    return Some(value);
                }
            }
        }
    }
    None
}

fn extract_xmp_string(bytes: &[u8], names: &[&str]) -> Option<String> {
    let content = String::from_utf8_lossy(bytes);
    for name in names {
        for prefix in [
            format!("{name}=\""),
            format!("{name}='"),
            format!("{name}>"),
        ] {
            if let Some(index) = content.find(&prefix) {
                let rest = content[index + prefix.len()..].trim_start();
                let end = rest
                    .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '<'))
                    .unwrap_or(rest.len());
                let value = rest[..end].trim();
                if !value.is_empty() {
                    return Some(value.to_string());
                }
            }
        }
    }
    None
}

fn is_raw_extension(filename: &str) -> bool {
    matches!(
        Path::new(filename)
            .extension()
            .and_then(|value| value.to_str())
            .map(|value| value.to_ascii_lowercase())
            .as_deref(),
        Some(
            "nef"
                | "nrw"
                | "arw"
                | "srf"
                | "sr2"
                | "cr2"
                | "cr3"
                | "crw"
                | "dng"
                | "raf"
                | "rw2"
                | "orf"
                | "pef"
                | "srw"
                | "iiq"
        )
    )
}

fn parse_raw_metadata(path: &Path, out: &mut ExtractedMetadata) {
    let Ok(source) = RawSource::new(path) else {
        return;
    };
    let Ok(decoder) = global_loader().get_decoder(&source) else {
        return;
    };
    let params = RawDecodeParams::default();
    if let Ok(meta) = decoder.raw_metadata(&source, &params) {
        if let Some(lens) = meta.lens {
            let name = lens.lens_name.trim().to_string();
            if !name.is_empty() {
                out.lens_model = Some(name);
            }
        }
    }
    let Ok(RawImage {
        width,
        height,
        active_area,
        crop_area,
        ..
    }) = decoder.raw_image(&source, &params, true)
    else {
        return;
    };
    let active = active_area.unwrap_or_else(|| {
        rawler::imgop::Rect::new(
            rawler::imgop::Point::zero(),
            rawler::imgop::Dim2::new(width, height),
        )
    });
    let make_upper = out.make.as_deref().unwrap_or("").to_ascii_uppercase();
    let mut computed_width = i64::try_from(active.d.w).unwrap_or(0);
    let mut computed_height = i64::try_from(active.d.h).unwrap_or(0);
    if make_upper.contains("PANASONIC") {
        computed_width += 16;
        computed_height += 16;
    } else if make_upper.contains("FUJI") {
        if let Some(crop) = crop_area {
            let ltrb = crop.as_ltrb();
            computed_width = i64::try_from(ltrb[2]).unwrap_or(computed_width);
            computed_height = i64::try_from(ltrb[3].saturating_sub(3)).unwrap_or(computed_height);
        }
    }
    if make_upper.contains("SONY") {
        if out.width.is_none() || out.height.is_none() {
            out.width = Some(
                i64::try_from(width)
                    .unwrap_or(computed_width)
                    .saturating_sub(24),
            );
            out.height = Some(i64::try_from(height).unwrap_or(computed_height));
        }
    } else if computed_width > 0 && computed_height > 0 {
        out.width = Some(computed_width);
        out.height = Some(computed_height);
    }
}

pub fn probe_keyframes(path: &Path) -> Option<VideoKeyframes> {
    let output = std::process::Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "packet=pts,duration,flags",
            "-of",
            "csv=p=0",
        ])
        .arg(path)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let mut total_duration = 0i64;
    let mut post_discard: Vec<(i64, i64)> = Vec::new();
    let mut pts = Vec::new();
    let mut acc_duration = Vec::new();
    let mut own_duration = Vec::new();
    for line in text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let mut fields = line.split(',');
        let Some(pts_text) = fields.next() else { continue };
        let Some(duration_text) = fields.next() else { continue };
        let Some(flags) = fields.next() else { continue };
        let Ok(packet_pts) = pts_text.trim().parse::<i64>() else { continue };
        let Ok(packet_duration) = duration_text.trim().parse::<i64>() else { continue };
        let flags = flags.trim();
        if flags.is_empty() {
            continue;
        }
        total_duration += packet_duration;
        let is_discard = flags.as_bytes().get(1).copied() == Some(b'D');
        if !is_discard {
            post_discard.push((packet_pts, packet_duration));
        }
        if flags.as_bytes().first().copied() == Some(b'K') {
            pts.push(packet_pts);
            acc_duration.push(total_duration);
            own_duration.push(packet_duration);
        }
    }
    if post_discard.is_empty() {
        return None;
    }
    let packet_count = post_discard.len() as i64;
    let output_frames = if total_duration > 0 {
        cfr_output_frames(&mut post_discard, packet_count as f64 / total_duration as f64)
    } else {
        packet_count
    };
    Some(VideoKeyframes {
        pts,
        acc_duration,
        own_duration,
        total_duration,
        packet_count,
        output_frames,
    })
}

fn cfr_output_frames(packets: &mut Vec<(i64, i64)>, slots_per_tick: f64) -> i64 {
    packets.sort_by_key(|(pts, _)| *pts);
    let first_pts = packets.first().map(|(pts, _)| *pts).unwrap_or(0);
    let mut output_frames = 0i64;
    let mut next_pts = 0.0f64;
    for (pts, duration) in packets.iter() {
        let sync_ipts = (*pts - first_pts) as f64 * slots_per_tick;
        let duration = *duration as f64 * slots_per_tick;
        let mut delta0 = sync_ipts - next_pts;
        let delta = delta0 + duration;
        if delta0 < 0.0 && delta > 0.0 {
            delta0 = 0.0;
        }
        let nb = if delta < -1.1 {
            0.0
        } else if delta > 1.1 {
            delta.round()
        } else {
            1.0
        };
        let _ = delta0;
        output_frames += nb as i64;
        next_pts += nb;
    }
    output_frames
}

pub fn extract_metadata(bytes: &[u8], path: &Path, filename: &str) -> ExtractedMetadata {
    let mut out = ExtractedMetadata::default();
    let extension = Path::new(filename)
        .extension()
        .and_then(|value| value.to_str())
        .map(|value| value.to_ascii_lowercase())
        .unwrap_or_default();
    let raw = is_raw_extension(filename);

    if bytes.starts_with(&[0xFF, 0xD8]) {
        parse_jpeg_exif(bytes, &mut out);
    } else if raw {
        if extension == "raf" && bytes.len() > 92 {
            let offset = read_u32_be(bytes, 84).unwrap_or(0) as usize;
            if offset > 0 && offset < bytes.len() && bytes[offset..].starts_with(&[0xFF, 0xD8]) {
                parse_jpeg_exif(&bytes[offset..], &mut out);
            }
        } else if bytes.starts_with(b"II") || bytes.starts_with(b"MM") {
            parse_tiff_metadata(bytes, 0, &mut out);
        }
    } else if matches!(extension.as_str(), "heic" | "heif" | "avif" | "hif") {
        parse_heic_exif(bytes, &mut out);
    } else if bytes.starts_with(b"RIFF") && bytes.len() > 12 && &bytes[8..12] == b"WEBP" {
        parse_webp_exif(bytes, &mut out);
    } else if matches!(extension.as_str(), "tif" | "tiff" | "dng") {
        parse_tiff_metadata(bytes, 0, &mut out);
    }

    if !raw {
        if matches!(extension.as_str(), "heic" | "heif" | "avif" | "hif") {
            if let Some((width, height)) = parse_ispe_dimensions(bytes) {
                out.width = Some(width);
                out.height = Some(height);
            }
        } else if extension == "jxl" {
            if let Ok(image) = jxl_oxide::JxlImage::builder().read(Cursor::new(bytes)) {
                out.width = Some(i64::from(image.width()));
                out.height = Some(i64::from(image.height()));
            }
        } else if matches!(
            extension.as_str(),
            "jpg" | "jpeg" | "png" | "webp" | "gif" | "bmp"
        ) {
            if let Ok(reader) = image::ImageReader::new(Cursor::new(bytes)).with_guessed_format() {
                if let Ok((width, height)) = reader.into_dimensions() {
                    if out.width.is_none() {
                        out.width = Some(i64::from(width));
                    }
                    if out.height.is_none() {
                        out.height = Some(i64::from(height));
                    }
                }
            }
        }
    }
    if raw {
        parse_raw_metadata(path, &mut out);
    }

    if out.rating.is_none() {
        out.rating = extract_xmp_rating(bytes);
    }
    if out.live_photo_cid.is_none() {
        out.live_photo_cid = extract_xmp_string(
            bytes,
            &[
                "ContentIdentifier",
                "MediaGroupUUID",
                "xmpMM:MediaGroupUUID",
            ],
        );
    }
    if out.auto_stack_id.is_none() {
        out.auto_stack_id = extract_xmp_string(
            bytes,
            &["BurstID", "BurstUUID", "CameraBurstID", "MediaUniqueID"],
        );
    }
    if out.colorspace.is_none() {
        out.colorspace = extract_xmp_string(bytes, &["ColorSpace"]);
    }
    if out.lens_model.is_none() {
        out.lens_model = extract_xmp_string(bytes, &["aux:Lens", "exifEX:LensModel"]);
    }
    if matches!(extension.as_str(), "jpg" | "jpeg" | "heic" | "heif") {
        out.motion_video = parse_motion_video(bytes);
    }
    if out.date_time_original.is_none() {
        if let Some(date) = extract_xmp_string(bytes, &["DateTimeOriginal", "CreateDate"])
            .and_then(|value| parse_iso_datetime(&value))
        {
            apply_utc_dates(&mut out, date);
        } else if let Some(date) =
            extract_xmp_string(bytes, &["GPSTimeStamp"]).and_then(|value| parse_iso_datetime(&value))
        {
            apply_utc_dates(&mut out, date);
        }
    }
    let make_upper = out.make.as_deref().unwrap_or("").to_ascii_uppercase();
    out.lens_model = out.lens_model.take().and_then(|value| {
        let trimmed = value.trim().to_string();
        let trimmed = if make_upper.contains("RICOH") {
            trimmed
                .strip_prefix("GR LENS ")
                .map(ToString::to_string)
                .unwrap_or(trimmed)
        } else {
            trimmed
        };
        if trimmed.is_empty() || trimmed == "----" || trimmed.starts_with("Unknown") {
            None
        } else {
            Some(trimmed)
        }
    });
    if matches!(
        extension.as_str(),
        "mp4"
            | "mov"
            | "m4v"
            | "webm"
            | "mkv"
            | "avi"
            | "3gp"
            | "3gpp"
            | "mpg"
            | "mpeg"
            | "mpe"
            | "ts"
            | "m2ts"
            | "m2t"
            | "mts"
            | "wmv"
            | "insv"
    ) {
        if let Some((width, height, duration, fps)) = probe_video(path) {
            out.width = width.or(out.width);
            out.height = height.or(out.height);
            out.duration = duration;
            out.fps = fps;
        }
    }
    if let (Some(latitude), Some(longitude)) = (out.latitude, out.longitude) {
        if let Some(geo) = crate::geodata::reverse_geocode(latitude, longitude) {
            out.city = geo.city;
            out.state = geo.state;
            out.country = geo.country;
        }
    }
    if matches!(
        extension.as_str(),
        "mp4" | "mov" | "m4v" | "webm" | "mkv" | "avi" | "mpg" | "mpeg" | "3gp" | "3g2" | "wmv" | "ts" | "m2ts" | "mts" | "insv"
    ) && path.exists()
    {
        out.keyframes = probe_keyframes(path);
    }
    out.description = out.description.trim().to_string();
    out
}

pub fn exif_values(meta: &ExtractedMetadata, file_size: i64) -> [(&'static str, Value); 29] {
    [
        (
            "make",
            meta.make.clone().map(Value::String).unwrap_or(Value::Null),
        ),
        (
            "model",
            meta.model.clone().map(Value::String).unwrap_or(Value::Null),
        ),
        (
            "exifImageWidth",
            meta.width.map(|value| json!(value)).unwrap_or(Value::Null),
        ),
        (
            "exifImageHeight",
            meta.height.map(|value| json!(value)).unwrap_or(Value::Null),
        ),
        ("fileSizeInByte", json!(file_size)),
        (
            "orientation",
            meta.orientation
                .clone()
                .map(Value::String)
                .unwrap_or(Value::Null),
        ),
        (
            "dateTimeOriginal",
            meta.date_time_original
                .clone()
                .map(Value::String)
                .unwrap_or(Value::Null),
        ),
        ("modifyDate", Value::Null),
        (
            "lensModel",
            meta.lens_model
                .clone()
                .map(Value::String)
                .unwrap_or(Value::Null),
        ),
        (
            "fNumber",
            meta.f_number
                .map(|value| json!(value))
                .unwrap_or(Value::Null),
        ),
        (
            "focalLength",
            meta.focal_length
                .map(|value| json!(value))
                .unwrap_or(Value::Null),
        ),
        (
            "iso",
            meta.iso.map(|value| json!(value)).unwrap_or(Value::Null),
        ),
        (
            "latitude",
            meta.latitude
                .map(|value| json!(value))
                .unwrap_or(Value::Null),
        ),
        (
            "longitude",
            meta.longitude
                .map(|value| json!(value))
                .unwrap_or(Value::Null),
        ),
        (
            "city",
            meta.city.clone().map(Value::String).unwrap_or(Value::Null),
        ),
        (
            "state",
            meta.state.clone().map(Value::String).unwrap_or(Value::Null),
        ),
        (
            "country",
            meta.country
                .clone()
                .map(Value::String)
                .unwrap_or(Value::Null),
        ),
        ("description", Value::String(meta.description.clone())),
        (
            "fps",
            meta.fps.map(|value| json!(value)).unwrap_or(Value::Null),
        ),
        (
            "exposureTime",
            meta.exposure_time
                .clone()
                .map(Value::String)
                .unwrap_or(Value::Null),
        ),
        (
            "livePhotoCID",
            meta.live_photo_cid
                .clone()
                .map(Value::String)
                .unwrap_or(Value::Null),
        ),
        (
            "timeZone",
            meta.time_zone
                .clone()
                .map(Value::String)
                .unwrap_or(Value::Null),
        ),
        (
            "projectionType",
            meta.projection_type
                .clone()
                .map(Value::String)
                .unwrap_or(Value::Null),
        ),
        (
            "profileDescription",
            meta.profile_description
                .clone()
                .map(Value::String)
                .unwrap_or(Value::Null),
        ),
        (
            "colorspace",
            meta.colorspace
                .clone()
                .map(Value::String)
                .unwrap_or(Value::Null),
        ),
        (
            "bitsPerSample",
            meta.bits_per_sample
                .map(|value| json!(value))
                .unwrap_or(Value::Null),
        ),
        (
            "autoStackId",
            meta.auto_stack_id
                .clone()
                .map(Value::String)
                .unwrap_or(Value::Null),
        ),
        (
            "rating",
            meta.rating.map(|value| json!(value)).unwrap_or(Value::Null),
        ),
        ("tags", Value::Null),
    ]
}
