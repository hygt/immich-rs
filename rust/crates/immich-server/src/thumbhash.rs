use std::f64::consts::PI;

fn js_round(value: f64) -> i64 {
    (value + 0.5).floor() as i64
}

fn encode_channel(
    channel: &[f64],
    width: usize,
    height: usize,
    nx: usize,
    ny: usize,
) -> (f64, Vec<f64>, f64) {
    let mut dc = 0.0f64;
    let mut ac = Vec::new();
    let mut scale = 0.0f64;
    let mut fx = vec![0.0f64; width];
    for cy in 0..ny {
        let mut cx = 0usize;
        while cx * ny < nx * (ny.saturating_sub(cy)) {
            let mut value = 0.0f64;
            for x in 0..width {
                fx[x] = (PI / width as f64 * cx as f64 * (x as f64 + 0.5)).cos();
            }
            for y in 0..height {
                let fy = (PI / height as f64 * cy as f64 * (y as f64 + 0.5)).cos();
                for x in 0..width {
                    value += channel[x + y * width] * fx[x] * fy;
                }
            }
            value /= (width * height) as f64;
            if cx != 0 || cy != 0 {
                ac.push(value);
                scale = scale.max(value.abs());
            } else {
                dc = value;
            }
            cx += 1;
        }
    }
    if scale != 0.0 {
        for value in &mut ac {
            *value = 0.5 + 0.5 / scale * *value;
        }
    }
    (dc, ac, scale)
}

pub fn encode_rgba(width: usize, height: usize, rgba: &[u8]) -> Option<Vec<u8>> {
    if width == 0 || height == 0 || width > 100 || height > 100 || rgba.len() < width * height * 4 {
        return None;
    }
    let mut avg_r = 0.0f64;
    let mut avg_g = 0.0f64;
    let mut avg_b = 0.0f64;
    let mut avg_a = 0.0f64;
    for index in 0..width * height {
        let offset = index * 4;
        let alpha = rgba[offset + 3] as f64 / 255.0;
        avg_r += alpha / 255.0 * rgba[offset] as f64;
        avg_g += alpha / 255.0 * rgba[offset + 1] as f64;
        avg_b += alpha / 255.0 * rgba[offset + 2] as f64;
        avg_a += alpha;
    }
    if avg_a != 0.0 {
        avg_r /= avg_a;
        avg_g /= avg_a;
        avg_b /= avg_a;
    }
    let has_alpha = avg_a < (width * height) as f64;
    let l_limit = if has_alpha { 5.0 } else { 7.0 };
    let max_dim = width.max(height) as f64;
    let lx = js_round(l_limit * width as f64 / max_dim).max(1) as usize;
    let ly = js_round(l_limit * height as f64 / max_dim).max(1) as usize;
    let mut l = vec![0.0f64; width * height];
    let mut p = vec![0.0f64; width * height];
    let mut q = vec![0.0f64; width * height];
    let mut a = vec![0.0f64; width * height];
    for index in 0..width * height {
        let offset = index * 4;
        let alpha = rgba[offset + 3] as f64 / 255.0;
        let r = avg_r * (1.0 - alpha) + alpha / 255.0 * rgba[offset] as f64;
        let g = avg_g * (1.0 - alpha) + alpha / 255.0 * rgba[offset + 1] as f64;
        let b = avg_b * (1.0 - alpha) + alpha / 255.0 * rgba[offset + 2] as f64;
        l[index] = (r + g + b) / 3.0;
        p[index] = (r + g) / 2.0 - b;
        q[index] = r - g;
        a[index] = alpha;
    }
    let (l_dc, l_ac, l_scale) = encode_channel(&l, width, height, lx.max(3), ly.max(3));
    let (p_dc, p_ac, p_scale) = encode_channel(&p, width, height, 3, 3);
    let (q_dc, q_ac, q_scale) = encode_channel(&q, width, height, 3, 3);
    let (a_dc, a_ac, a_scale) = if has_alpha {
        encode_channel(&a, width, height, 5, 5)
    } else {
        (0.0, Vec::new(), 0.0)
    };
    let is_landscape = width > height;
    let header24 = (js_round(63.0 * l_dc)
        | (js_round(31.5 + 31.5 * p_dc) << 6)
        | (js_round(31.5 + 31.5 * q_dc) << 12)
        | (js_round(31.0 * l_scale) << 18)
        | (i64::from(has_alpha) << 23)) as u32;
    let header16 = ((if is_landscape { ly } else { lx }) as i64
        | (js_round(63.0 * p_scale) << 3)
        | (js_round(63.0 * q_scale) << 9)
        | (i64::from(is_landscape) << 15)) as u16;
    let mut hash = vec![
        (header24 & 0xFF) as u8,
        ((header24 >> 8) & 0xFF) as u8,
        ((header24 >> 16) & 0xFF) as u8,
        (header16 & 0xFF) as u8,
        ((header16 >> 8) & 0xFF) as u8,
    ];
    let ac_start = if has_alpha { 6 } else { 5 };
    if has_alpha {
        hash.push((js_round(15.0 * a_dc) | (js_round(15.0 * a_scale) << 4)) as u8);
    }
    let mut ac_index = 0usize;
    let channels: Vec<&Vec<f64>> = if has_alpha {
        vec![&l_ac, &p_ac, &q_ac, &a_ac]
    } else {
        vec![&l_ac, &p_ac, &q_ac]
    };
    for channel in channels {
        for value in channel {
            let position = ac_start + (ac_index >> 1);
            if hash.len() <= position {
                hash.resize(position + 1, 0);
            }
            let quantized = js_round(15.0 * value).clamp(0, 15) as u8;
            hash[position] |= quantized << ((ac_index & 1) << 2);
            ac_index += 1;
        }
    }
    Some(hash)
}

pub fn hash_bytes(bytes: &[u8]) -> Option<Vec<u8>> {
    let image = immich_ml::image_ops::decode_image_srgb(bytes).ok()?;
    let thumbnail = image.thumbnail(100, 100);
    let rgba = thumbnail.to_rgba8();
    encode_rgba(rgba.width() as usize, rgba.height() as usize, rgba.as_raw())
}
