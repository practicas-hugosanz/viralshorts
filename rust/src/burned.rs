//! Subtitulos que ya vienen pegados en la imagen del video original.
//!
//! Un programa de television o un video ya subtitulado trae su propio texto
//! abajo. Si encima se ponen los nuestros salen dos capas de texto, y las
//! suyas, ademas, cortadas por los lados al pasar a vertical. Aqui se busca esa
//! franja para recortarla antes de reencuadrar.
//!
//! Se mira una docena de fotogramas pequenos. Un subtitulo se reconoce por tres
//! cosas a la vez: muchos saltos bruscos entre blanco y oscuro (letras claras
//! con borde negro) en unas pocas filas de la parte de abajo, centrados, y que
//! cambian de un fotograma a otro (el texto va pasando). Un logo o un marcador
//! fijo no cambia; el texto de una escena (un cartel) no sale en casi todos los
//! fotogramas a la misma altura. Ante la duda, no se recorta nada.

use std::path::Path;

use crate::facecrop::{Frame, FrameReader};

/// Fotogramas que se miran del clip.
const SAMPLES: f64 = 12.0;
/// Ancho al que se reducen: de sobra para ver letras de subtitulo.
const WIDTH: usize = 480;
/// Como mucho se recorta este trozo de abajo.
const MAX_BAND: f64 = 0.32;

/// Fraccion de la altura (contando desde abajo) que ocupan los subtitulos
/// pegados del tramo, o None si no los hay.
pub fn detect(video: &Path, start: f64, duration: f64, source_w: i64, source_h: i64) -> Option<f64> {
    if source_w <= 0 || source_h <= 0 || source_h >= source_w {
        return None; // un video vertical ya es un short: no se toca
    }
    let height = ((WIDTH as f64 * source_h as f64 / source_w as f64) as usize).max(2) & !1;
    let interval = (duration / SAMPLES).max(0.2);
    let frames: Vec<Frame> = FrameReader::open(video, start, duration, interval, WIDTH, height).ok()?.collect();
    let band = band_of(&frames);
    if let Some(band) = band {
        log::info!("El video trae subtitulos pegados en el {:.0}% de abajo: se recorta esa franja.", band * 100.0);
    }
    band
}

/// Lo mismo, sobre fotogramas ya leidos.
pub fn band_of(frames: &[Frame]) -> Option<f64> {
    if frames.len() < 4 {
        return None;
    }
    let (w, h) = (frames[0].width, frames[0].height);
    let grays: Vec<Vec<u8>> = frames.iter().filter(|f| (f.width, f.height) == (w, h)).map(Frame::gray).collect();
    let from = (h as f64 * (1.0 - MAX_BAND)) as usize;

    // Por fotograma: el bloque de texto centrado de la parte de abajo (filas).
    let mut blocks: Vec<Option<(usize, usize)>> = Vec::new();
    for gray in &grays {
        blocks.push(text_block(gray, w, h, from));
    }
    let found: Vec<(usize, (usize, usize))> = blocks.iter().enumerate().filter_map(|(i, b)| b.map(|b| (i, b))).collect();
    if (found.len() as f64) < grays.len() as f64 * 0.4 {
        return None;
    }

    // El texto cambia: en la franja, un fotograma se parece poco al siguiente.
    let top = {
        let mut tops: Vec<usize> = found.iter().map(|(_, b)| b.0).collect();
        tops.sort_unstable();
        tops[tops.len() / 10]
    };
    let bottom = found.iter().map(|(_, b)| b.1).max()?;
    let mut changes = Vec::new();
    for pair in found.windows(2) {
        let (a, b) = (&grays[pair[0].0], &grays[pair[1].0]);
        let mut total = 0u64;
        let mut count = 0u64;
        for y in top..=bottom {
            for x in w / 10..w - w / 10 {
                total += (a[y * w + x] as i32 - b[y * w + x] as i32).unsigned_abs() as u64;
                count += 1;
            }
        }
        changes.push(total as f64 / count.max(1) as f64);
    }
    changes.sort_by(|a, b| a.total_cmp(b));
    if changes.is_empty() || changes[changes.len() / 2] < 6.0 {
        return None; // siempre igual: un logo o un rotulo fijo
    }

    let margin = (h as f64 * 0.015) as usize;
    let band = (h - top.saturating_sub(margin)) as f64 / h as f64;
    (band <= MAX_BAND + 0.02).then_some((band * 1000.0).round() / 1000.0)
}

/// Saltos claro-oscuro de una fila, dentro del 80% central. Devuelve cuantos
/// hay y su posicion media.
fn row_edges(gray: &[u8], w: usize, y: usize) -> (usize, f64) {
    let row = &gray[y * w..(y + 1) * w];
    let (mut count, mut sum) = (0usize, 0.0);
    for x in w / 10..w - w / 10 - 1 {
        let (a, b) = (row[x], row[x + 1]);
        if a.abs_diff(b) >= 100 && a.max(b) >= 180 {
            count += 1;
            sum += x as f64;
        }
    }
    (count, if count > 0 { sum / count as f64 } else { 0.0 })
}

/// El bloque de filas con texto centrado mas grande de la parte de abajo.
fn text_block(gray: &[u8], w: usize, h: usize, from: usize) -> Option<(usize, usize)> {
    let needed = (w / 40).max(6);
    let rows: Vec<bool> = (from..h)
        .map(|y| {
            let (count, mean) = row_edges(gray, w, y);
            count >= needed && (mean - w as f64 / 2.0).abs() < w as f64 * 0.15
        })
        .collect();
    let mut best: Option<(usize, usize)> = None;
    let mut start: Option<usize> = None;
    let mut gap = 0;
    for (i, text) in rows.iter().enumerate() {
        if *text {
            start.get_or_insert(i);
            gap = 0;
        } else if let Some(s) = start {
            gap += 1;
            if gap > 3 {
                let block = (s + from, i - gap + from);
                if best.is_none_or(|b| block.1 - block.0 > b.1 - b.0) {
                    best = Some(block);
                }
                start = None;
                gap = 0;
            }
        }
    }
    if let Some(s) = start {
        let block = (s + from, rows.len() - 1 - gap + from);
        if best.is_none_or(|b| block.1 - block.0 > b.1 - b.0) {
            best = Some(block);
        }
    }
    // Una linea de subtitulo mide entre el 3% y el 20% del alto.
    best.filter(|(a, b)| {
        let tall = (b - a + 1) as f64 / h as f64;
        (0.03..=0.2).contains(&tall)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: usize = 480;
    const H: usize = 270;

    /// Un fotograma con fondo que se mueve y, si se pide, "letras" claras con
    /// borde oscuro entre las filas `rows`, centradas, con un dibujo `seed`.
    fn frame(seed: usize, text: Option<(usize, usize)>, centre: usize) -> Frame {
        let mut bgr = vec![0u8; W * H * 3];
        for y in 0..H {
            for x in 0..W {
                let v = (60 + (x + y + seed * 7) % 50) as u8;
                bgr[(y * W + x) * 3..(y * W + x) * 3 + 3].copy_from_slice(&[v, v, v]);
            }
        }
        if let Some((a, b)) = text {
            for y in a..=b {
                let mut x = centre - 90;
                let mut letter = seed;
                while x < centre + 90 {
                    let stroke = 2 + letter % 3;
                    for dx in 0..stroke {
                        bgr[(y * W + x + dx) * 3..(y * W + x + dx) * 3 + 3].copy_from_slice(&[245, 245, 245]);
                    }
                    bgr[(y * W + x + stroke) * 3..(y * W + x + stroke) * 3 + 3].copy_from_slice(&[10, 10, 10]);
                    x += stroke + 3 + (letter * 5 + y) % 4;
                    letter += 1;
                }
            }
        }
        Frame { width: W, height: H, bgr }
    }

    #[test]
    fn unos_subtitulos_abajo_se_recortan() {
        // Texto en 8 de 12 fotogramas, cambiando, entre las filas 225 y 248.
        let frames: Vec<Frame> = (0..12).map(|i| frame(i, (i % 3 != 0).then_some((225, 248)), 240)).collect();
        let band = band_of(&frames).expect("deberia verlos");
        let esperado = (H - 225) as f64 / H as f64;
        assert!(band >= esperado && band < esperado + 0.03, "{band} vs {esperado}");
    }

    #[test]
    fn sin_texto_no_se_toca() {
        let frames: Vec<Frame> = (0..12).map(|i| frame(i, None, 240)).collect();
        assert_eq!(band_of(&frames), None);
    }

    #[test]
    fn un_rotulo_fijo_no_es_un_subtitulo() {
        // El mismo texto en todos los fotogramas y sin fondo que cambie debajo.
        let fijo = frame(0, Some((225, 248)), 240);
        let frames: Vec<Frame> = (0..12).map(|_| fijo.clone()).collect();
        assert_eq!(band_of(&frames), None);
    }

    #[test]
    fn texto_en_una_esquina_o_en_pocos_fotogramas_tampoco() {
        let esquina: Vec<Frame> = (0..12).map(|i| frame(i, Some((225, 248)), 360)).collect();
        assert_eq!(band_of(&esquina), None, "no esta centrado");
        let pocos: Vec<Frame> = (0..12).map(|i| frame(i, (i < 3).then_some((225, 248)), 240)).collect();
        assert_eq!(band_of(&pocos), None, "un cartel que sale un momento");
    }

    #[test]
    fn un_video_vertical_no_se_mira() {
        assert_eq!(detect(Path::new("no_existe.mp4"), 0.0, 10.0, 1080, 1920), None);
    }
}

#[cfg(test)]
mod real {
    /// Con un video de verdad: `VS_BURNED=ruta.mp4 cargo test -- --ignored burned::real`.
    #[test]
    #[ignore]
    fn con_un_video_de_verdad() {
        let Ok(path) = std::env::var("VS_BURNED") else { return };
        let info = crate::ffmpeg::probe(std::path::Path::new(&path)).unwrap();
        println!("BANDA {:?}", super::detect(std::path::Path::new(&path), 0.0, info.duration, info.width, info.height));
    }
}
