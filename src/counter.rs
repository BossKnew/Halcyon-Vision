//! Deterministic, limited-range NV12 test picture. A complete pair of
//! transport ticks carries *identical* pixels, including its counter.
const FONT: [[u8; 7]; 10] = [
    [14, 17, 19, 21, 25, 17, 14],
    [4, 12, 4, 4, 4, 4, 14],
    [14, 17, 1, 2, 4, 8, 31],
    [30, 1, 1, 14, 1, 1, 30],
    [2, 6, 10, 18, 31, 2, 2],
    [31, 16, 16, 30, 1, 1, 30],
    [14, 16, 16, 30, 17, 17, 14],
    [31, 1, 2, 4, 8, 8, 8],
    [14, 17, 17, 14, 17, 17, 14],
    [14, 17, 17, 15, 1, 1, 14],
];

pub(crate) fn render(nv12: &mut [u8], tick: u64) {
    let tick = (tick & !1) as usize;
    let id = tick / 2;
    let w = 3840;
    let (y, uv) = nv12.split_at_mut(w * 2160);
    y.fill(37);
    uv.fill(128);
    // Textured moving objects, opposing motion and occlusions.
    for band in 0..6 {
        let speed = 8 + band * 6;
        let phase = id * speed % 5760;
        let travel = phase.min(5760 - phase);
        let left = 96 + if band % 2 == 0 { travel } else { 2880 - travel };
        let top = 260 + 306 * band;
        for j in 0..260 {
            let row = &mut y[(top + j) * w + left..][..768];
            for (i, tile) in row.as_chunks_mut::<32>().0.iter_mut().enumerate() {
                tile.fill(if i == 0 || (i + j / 32) % 2 == 0 { 210 } else { 118 });
            }
        }
        for j in 0..130 {
            let offset = (top / 2 + j) * w + left;
            for pair in uv[offset..][..768].as_chunks_mut::<2>().0 {
                pair.copy_from_slice(if band % 2 == 0 { &[151, 82] } else { &[87, 153] });
            }
        }
    }
    for j in 232..2112 {
        for left in [912, 1896, 2880] {
            y[j * w + left..][..48].fill(74);
        }
    }
    // 256x64 at (128,128). Complementary Gray cells detect corrupted reads.
    // Only original frames are expected to decode. Interpolated digits may mix.
    let mut block = |x: usize, top: usize, width: usize, h: usize, luma: u8| {
        for row in top..top + h {
            y[(128 + row) * w + 128 + x..][..width].fill(luma);
        }
    };
    block(0, 0, 256, 64, 16);
    let gray = id ^ (id >> 1);
    for bit in 0..10 {
        let set = (gray >> bit) & 1 == 1;
        block(8 + 24 * bit, 2, 11, 11, if set { 235 } else { 16 });
        block(20 + 24 * bit, 2, 11, 11, if set { 16 } else { 235 });
    }
    for i in 0..4 {
        let digit = tick / [1000, 100, 10, 1][i] % 10;
        for (j, mask) in FONT[digit].iter().enumerate() {
            for k in 0..5 {
                if mask & (16 >> k) != 0 {
                    block(28 + 52 * i + k * 7, 17 + j * 6, 7, 6, 235);
                }
            }
        }
    }
}

#[cfg(test)]
#[test]
fn counter_preserves_transport_duplicates() {
    let mut frame = vec![0; 3840 * 2160 * 3 / 2];
    render(&mut frame, 100);
    let saved = frame.clone();
    render(&mut frame, 101);
    assert_eq!(frame, saved);
    render(&mut frame, 102);
    assert_ne!(frame, saved);
}
