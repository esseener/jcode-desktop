//! [INPUT]: 仅依赖 Rust 标准库完成 ISO/IEC 18004 QR 编码；渲染函数依赖 gpui 的 canvas / quad API。
//! [OUTPUT]: 导出 `QrMatrix`、`encode`（Version 1..=10、纠错级别 M、Byte 模式）与 `render_qr` GPUI 渲染器。
//! [POS]: workspace 的叶子模块；workspace_weixin 的扫码卡片调用 `encode` 与 `render_qr`。
//! [PROTOCOL]: Update this header on change, then check CLAUDE.md

use gpui::prelude::*;
use gpui::{Bounds, point, px};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QrMatrix {
    pub size: usize,
    pub modules: Vec<bool>,
}

impl QrMatrix {
    #[allow(dead_code)]
    pub fn get(&self, x: usize, y: usize) -> bool {
        x < self.size && y < self.size && self.modules[y * self.size + x]
    }
}

/// ISO/IEC 18004 Table 9 parameters for every supported Version at EC level M.
#[derive(Clone, Copy)]
struct VersionSpec {
    version: usize,
    total_codewords: usize,
    ec_per_block: usize,
    blocks_g1: usize,
    data_cw_g1: usize,
    blocks_g2: usize,
    data_cw_g2: usize,
}

const VERSIONS_M: [VersionSpec; 10] = [
    VersionSpec {
        version: 1,
        total_codewords: 26,
        ec_per_block: 10,
        blocks_g1: 1,
        data_cw_g1: 16,
        blocks_g2: 0,
        data_cw_g2: 0,
    },
    VersionSpec {
        version: 2,
        total_codewords: 44,
        ec_per_block: 16,
        blocks_g1: 1,
        data_cw_g1: 28,
        blocks_g2: 0,
        data_cw_g2: 0,
    },
    VersionSpec {
        version: 3,
        total_codewords: 70,
        ec_per_block: 26,
        blocks_g1: 1,
        data_cw_g1: 44,
        blocks_g2: 0,
        data_cw_g2: 0,
    },
    VersionSpec {
        version: 4,
        total_codewords: 100,
        ec_per_block: 18,
        blocks_g1: 2,
        data_cw_g1: 32,
        blocks_g2: 0,
        data_cw_g2: 0,
    },
    VersionSpec {
        version: 5,
        total_codewords: 134,
        ec_per_block: 24,
        blocks_g1: 2,
        data_cw_g1: 43,
        blocks_g2: 0,
        data_cw_g2: 0,
    },
    VersionSpec {
        version: 6,
        total_codewords: 172,
        ec_per_block: 16,
        blocks_g1: 4,
        data_cw_g1: 27,
        blocks_g2: 0,
        data_cw_g2: 0,
    },
    VersionSpec {
        version: 7,
        total_codewords: 196,
        ec_per_block: 18,
        blocks_g1: 4,
        data_cw_g1: 31,
        blocks_g2: 0,
        data_cw_g2: 0,
    },
    VersionSpec {
        version: 8,
        total_codewords: 242,
        ec_per_block: 22,
        blocks_g1: 2,
        data_cw_g1: 38,
        blocks_g2: 2,
        data_cw_g2: 39,
    },
    VersionSpec {
        version: 9,
        total_codewords: 292,
        ec_per_block: 22,
        blocks_g1: 3,
        data_cw_g1: 36,
        blocks_g2: 2,
        data_cw_g2: 37,
    },
    VersionSpec {
        version: 10,
        total_codewords: 346,
        ec_per_block: 26,
        blocks_g1: 4,
        data_cw_g1: 43,
        blocks_g2: 1,
        data_cw_g2: 44,
    },
];

const FORMAT_MASK: u32 = 0x5412;
const FORMAT_GENERATOR: u32 = 0x537;
const VERSION_GENERATOR: u32 = 0x1F25;

/// Encodes `text` as UTF-8 bytes in Byte mode with EC level M.
/// Returns `None` when the payload exceeds Version 10-M's 213-byte capacity.
pub fn encode(text: &str) -> Option<QrMatrix> {
    let data = text.as_bytes();
    let spec = VERSIONS_M
        .iter()
        .find(|spec| byte_capacity(spec) >= data.len())?;
    let codewords = build_codewords(data, spec);
    debug_assert_eq!(codewords.len(), spec.total_codewords);

    let version = spec.version;
    let size = version * 4 + 17;
    let mut base = Grid::new(version);
    base.draw_finder(0, 0);
    base.draw_finder(size - 7, 0);
    base.draw_finder(0, size - 7);
    base.draw_timing();
    base.draw_alignment(version);
    base.reserve_format_info();
    base.draw_dark_module(version);
    base.draw_version_info(version);
    base.draw_codewords(&codewords);

    let mut best_score = u32::MAX;
    let mut best_modules: Option<Vec<bool>> = None;
    for mask in 0..8u8 {
        let mut candidate = base.clone();
        for y in 0..size {
            for x in 0..size {
                let index = y * size + x;
                if candidate.is_function[index] {
                    continue;
                }
                if mask_bit(mask, x, y) {
                    candidate.modules[index] = !candidate.modules[index];
                }
            }
        }
        candidate.draw_format_info(mask);
        let score = penalty_score(size, &candidate.modules);
        if score < best_score {
            best_score = score;
            best_modules = Some(candidate.modules);
        }
    }
    best_modules.map(|modules| QrMatrix { size, modules })
}

/// Renders `matrix` through gpui's canvas using exact integer device pixels per
/// module plus an ISO/IEC 18004 4-module white quiet zone, guaranteeing exact
/// 1:1:3:1:1 finder ratios and instant scanning at every display scale.
pub fn render_qr(matrix: &QrMatrix, pixel_size: f32) -> gpui::AnyElement {
    let size = matrix.size;
    let modules = matrix.modules.clone();
    gpui::canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let scale_factor = window.scale_factor().max(1.0);
            window.paint_quad(gpui::fill(bounds, gpui::white()));

            let total_modules = (size + 8) as f32;
            let side = f32::from(bounds.size.width).min(f32::from(bounds.size.height));
            let side_dev = (side * scale_factor).floor();
            let cell_dev = (side_dev / total_modules).floor().max(1.0);
            let grid_dev = cell_dev * size as f32;
            let pad_dev = ((side_dev - grid_dev) * 0.5).floor();
            let base_x_dev = (f32::from(bounds.origin.x) * scale_factor).round() + pad_dev;
            let base_y_dev = (f32::from(bounds.origin.y) * scale_factor).round() + pad_dev;
            let cell = cell_dev / scale_factor;

            for y in 0..size {
                let row = y * size;
                let top = (base_y_dev + y as f32 * cell_dev) / scale_factor;
                let mut x = 0usize;
                while x < size {
                    if !modules[row + x] {
                        x += 1;
                        continue;
                    }
                    let start = x;
                    while x < size && modules[row + x] {
                        x += 1;
                    }
                    let left = (base_x_dev + start as f32 * cell_dev) / scale_factor;
                    let width = ((x - start) as f32 * cell_dev) / scale_factor;
                    window.paint_quad(gpui::fill(
                        Bounds {
                            origin: point(px(left), px(top)),
                            size: gpui::size(px(width), px(cell)),
                        },
                        gpui::black(),
                    ));
                }
            }
        },
    )
    .w(px(pixel_size))
    .h(px(pixel_size))
    .flex_none()
    .into_any_element()
}

fn count_bits(version: usize) -> usize {
    if version <= 9 { 8 } else { 16 }
}

fn data_codewords(spec: &VersionSpec) -> usize {
    spec.blocks_g1 * spec.data_cw_g1 + spec.blocks_g2 * spec.data_cw_g2
}

fn byte_capacity(spec: &VersionSpec) -> usize {
    let bits = data_codewords(spec) * 8;
    bits.saturating_sub(4 + count_bits(spec.version)) / 8
}

fn push_bits(bits: &mut Vec<bool>, value: u32, count: usize) {
    for shift in (0..count).rev() {
        bits.push(((value >> shift) & 1) != 0);
    }
}

fn build_codewords(data: &[u8], spec: &VersionSpec) -> Vec<u8> {
    let total_data = data_codewords(spec);
    let capacity_bits = total_data * 8;
    let mut bits = Vec::with_capacity(capacity_bits);
    push_bits(&mut bits, 0b0100, 4);
    push_bits(&mut bits, data.len() as u32, count_bits(spec.version));
    for &byte in data {
        push_bits(&mut bits, u32::from(byte), 8);
    }
    let terminator = capacity_bits.saturating_sub(bits.len()).min(4);
    bits.resize(bits.len() + terminator, false);
    while bits.len() % 8 != 0 {
        bits.push(false);
    }
    let mut data_codewords: Vec<u8> = bits
        .chunks_exact(8)
        .map(|chunk| {
            chunk
                .iter()
                .fold(0u8, |acc, &bit| (acc << 1) | u8::from(bit))
        })
        .collect();
    let pads = [0xECu8, 0x11];
    let mut pad_index = 0usize;
    while data_codewords.len() < total_data {
        data_codewords.push(pads[pad_index % 2]);
        pad_index += 1;
    }

    let mut blocks: Vec<Vec<u8>> = Vec::with_capacity(spec.blocks_g1 + spec.blocks_g2);
    let mut offset = 0usize;
    for _ in 0..spec.blocks_g1 {
        blocks.push(data_codewords[offset..offset + spec.data_cw_g1].to_vec());
        offset += spec.data_cw_g1;
    }
    for _ in 0..spec.blocks_g2 {
        blocks.push(data_codewords[offset..offset + spec.data_cw_g2].to_vec());
        offset += spec.data_cw_g2;
    }
    debug_assert_eq!(offset, total_data);

    let divisor = rs_divisor(spec.ec_per_block);
    let ec_blocks: Vec<Vec<u8>> = blocks
        .iter()
        .map(|block| rs_remainder(block, &divisor))
        .collect();

    let mut result = Vec::with_capacity(spec.total_codewords);
    let max_data = spec.data_cw_g1.max(spec.data_cw_g2);
    for i in 0..max_data {
        for block in &blocks {
            if let Some(&value) = block.get(i) {
                result.push(value);
            }
        }
    }
    for i in 0..spec.ec_per_block {
        for block in &ec_blocks {
            result.push(block[i]);
        }
    }
    result
}

fn gf_mul(x: u8, y: u8) -> u8 {
    let mut product: u8 = 0;
    for shift in (0..8).rev() {
        let high = product >> 7;
        product = (product << 1) ^ if high != 0 { 0x1D } else { 0 };
        if (y >> shift) & 1 != 0 {
            product ^= x;
        }
    }
    product
}

fn rs_divisor(degree: usize) -> Vec<u8> {
    debug_assert!(degree >= 1);
    let mut result = vec![0u8; degree];
    result[degree - 1] = 1;
    let mut root: u8 = 1;
    for _ in 0..degree {
        for j in 0..degree {
            result[j] = gf_mul(result[j], root);
            if j + 1 < degree {
                result[j] ^= result[j + 1];
            }
        }
        root = gf_mul(root, 0x02);
    }
    result
}

fn rs_remainder(data: &[u8], divisor: &[u8]) -> Vec<u8> {
    let mut result = vec![0u8; divisor.len()];
    for &byte in data {
        let factor = byte ^ result[0];
        result.copy_within(1.., 0);
        let last = result.len() - 1;
        result[last] = 0;
        for (slot, &coefficient) in result.iter_mut().zip(divisor.iter()) {
            *slot ^= gf_mul(coefficient, factor);
        }
    }
    result
}

fn align_centers(version: usize) -> &'static [usize] {
    match version {
        1 => &[],
        2 => &[6, 18],
        3 => &[6, 22],
        4 => &[6, 26],
        5 => &[6, 30],
        6 => &[6, 34],
        7 => &[6, 22, 38],
        8 => &[6, 24, 42],
        9 => &[6, 26, 46],
        10 => &[6, 28, 50],
        _ => &[],
    }
}

#[derive(Clone)]
struct Grid {
    size: usize,
    modules: Vec<bool>,
    is_function: Vec<bool>,
}

impl Grid {
    fn new(version: usize) -> Self {
        let size = version * 4 + 17;
        Self {
            size,
            modules: vec![false; size * size],
            is_function: vec![false; size * size],
        }
    }

    fn index(&self, x: usize, y: usize) -> usize {
        y * self.size + x
    }

    fn set_function(&mut self, x: usize, y: usize, dark: bool) {
        let index = self.index(x, y);
        self.modules[index] = dark;
        self.is_function[index] = true;
    }

    /// Draws one 7×7 finder plus its light separator, clipped to the matrix.
    fn draw_finder(&mut self, left: usize, top: usize) {
        for dy in 0..9isize {
            for dx in 0..9isize {
                let x = left as isize + dx - 1;
                let y = top as isize + dy - 1;
                if x < 0 || y < 0 || x >= self.size as isize || y >= self.size as isize {
                    continue;
                }
                let inside = (1..=7).contains(&dx) && (1..=7).contains(&dy);
                let dark = if inside {
                    let fx = dx - 1;
                    let fy = dy - 1;
                    let border = fx == 0 || fx == 6 || fy == 0 || fy == 6;
                    let center = (2..=4).contains(&fx) && (2..=4).contains(&fy);
                    border || center
                } else {
                    false
                };
                self.set_function(x as usize, y as usize, dark);
            }
        }
    }

    fn draw_timing(&mut self) {
        for i in 8..self.size - 8 {
            let dark = i % 2 == 0;
            self.set_function(i, 6, dark);
            self.set_function(6, i, dark);
        }
    }

    fn draw_alignment(&mut self, version: usize) {
        let centers = align_centers(version);
        let Some(&last) = centers.last() else {
            return;
        };
        for &cy in centers {
            for &cx in centers {
                if (cx == 6 && cy == 6) || (cx == 6 && cy == last) || (cx == last && cy == 6) {
                    continue;
                }
                for dy in -2isize..=2 {
                    for dx in -2isize..=2 {
                        let x = (cx as isize + dx) as usize;
                        let y = (cy as isize + dy) as usize;
                        let ring = dx.abs().max(dy.abs());
                        self.set_function(x, y, ring != 1);
                    }
                }
            }
        }
    }

    fn reserve_format_info(&mut self) {
        let size = self.size;
        for y in 0..9 {
            if y != 6 {
                let index = self.index(8, y);
                self.is_function[index] = true;
            }
        }
        for x in 0..9 {
            if x != 6 {
                let index = self.index(x, 8);
                self.is_function[index] = true;
            }
        }
        for i in 0..8 {
            let index = self.index(size - 1 - i, 8);
            self.is_function[index] = true;
        }
        for i in 8..15 {
            let index = self.index(8, size - 15 + i);
            self.is_function[index] = true;
        }
    }

    fn draw_dark_module(&mut self, version: usize) {
        self.set_function(8, version * 4 + 9, true);
    }

    fn draw_version_info(&mut self, version: usize) {
        if version < 7 {
            return;
        }
        let data = version as u32;
        let mut rem = data;
        for _ in 0..12 {
            rem = (rem << 1) ^ ((rem >> 11) * VERSION_GENERATOR);
        }
        let bits = (data << 12) | rem;
        for i in 0..18 {
            let dark = ((bits >> i) & 1) != 0;
            let a = self.size - 11 + i % 3;
            let b = i / 3;
            self.set_function(a, b, dark);
            self.set_function(b, a, dark);
        }
    }

    fn draw_codewords(&mut self, codewords: &[u8]) {
        let size = self.size;
        let total_bits = codewords.len() * 8;
        let mut bit_index = 0usize;
        let mut right = size as isize - 1;
        while right >= 1 {
            if right == 6 {
                right = 5;
            }
            let column = right as usize;
            let upward = ((column + 1) & 2) == 0;
            for vert in 0..size {
                let y = if upward { size - 1 - vert } else { vert };
                for j in 0..2 {
                    let x = column - j;
                    let index = y * size + x;
                    if self.is_function[index] {
                        continue;
                    }
                    let dark = if bit_index < total_bits {
                        let byte = codewords[bit_index >> 3];
                        ((byte >> (7 - (bit_index & 7))) & 1) != 0
                    } else {
                        false
                    };
                    self.modules[index] = dark;
                    bit_index += 1;
                }
            }
            right -= 2;
        }
    }

    fn draw_format_info(&mut self, mask: u8) {
        let data = mask as u32;
        let mut rem = data;
        for _ in 0..10 {
            rem = (rem << 1) ^ ((rem >> 9) * FORMAT_GENERATOR);
        }
        let bits = ((data << 10) | rem) ^ FORMAT_MASK;
        let bit = |i: usize| ((bits >> i) & 1) != 0;

        for i in 0..6 {
            self.set_function(8, i, bit(i));
        }
        self.set_function(8, 7, bit(6));
        self.set_function(8, 8, bit(7));
        self.set_function(7, 8, bit(8));
        for i in 9..15 {
            self.set_function(14 - i, 8, bit(i));
        }

        for i in 0..8 {
            self.set_function(self.size - 1 - i, 8, bit(i));
        }
        for i in 8..15 {
            self.set_function(8, self.size - 15 + i, bit(i));
        }
        self.set_function(8, self.size - 8, true);
    }
}

fn mask_bit(mask: u8, x: usize, y: usize) -> bool {
    match mask {
        0 => (x + y) % 2 == 0,
        1 => y % 2 == 0,
        2 => x % 3 == 0,
        3 => (x + y) % 3 == 0,
        4 => (x / 3 + y / 2) % 2 == 0,
        5 => (x * y) % 2 + (x * y) % 3 == 0,
        6 => ((x * y) % 2 + (x * y) % 3) % 2 == 0,
        7 => ((x + y) % 2 + (x * y) % 3) % 2 == 0,
        _ => false,
    }
}

fn penalty_score(size: usize, modules: &[bool]) -> u32 {
    let mut score = 0u32;

    for y in 0..size {
        let mut run_color = false;
        let mut run_len = 0usize;
        for x in 0..size {
            let color = modules[y * size + x];
            if run_len > 0 && color == run_color {
                run_len += 1;
            } else {
                if run_len >= 5 {
                    score += (run_len - 2) as u32;
                }
                run_color = color;
                run_len = 1;
            }
        }
        if run_len >= 5 {
            score += (run_len - 2) as u32;
        }
    }
    for x in 0..size {
        let mut run_color = false;
        let mut run_len = 0usize;
        for y in 0..size {
            let color = modules[y * size + x];
            if run_len > 0 && color == run_color {
                run_len += 1;
            } else {
                if run_len >= 5 {
                    score += (run_len - 2) as u32;
                }
                run_color = color;
                run_len = 1;
            }
        }
        if run_len >= 5 {
            score += (run_len - 2) as u32;
        }
    }

    for y in 0..size - 1 {
        for x in 0..size - 1 {
            let color = modules[y * size + x];
            if color == modules[y * size + x + 1]
                && color == modules[(y + 1) * size + x]
                && color == modules[(y + 1) * size + x + 1]
            {
                score += 3;
            }
        }
    }

    const PATTERN_A: u32 = 0b0000_1011101;
    const PATTERN_B: u32 = 0b1011101_0000;
    for y in 0..size {
        let mut window: u32 = 0;
        for x in 0..size {
            window = ((window << 1) & 0x7FF) | u32::from(modules[y * size + x]);
            if x >= 10 && (window == PATTERN_A || window == PATTERN_B) {
                score += 40;
            }
        }
    }
    for x in 0..size {
        let mut window: u32 = 0;
        for y in 0..size {
            window = ((window << 1) & 0x7FF) | u32::from(modules[y * size + x]);
            if y >= 10 && (window == PATTERN_A || window == PATTERN_B) {
                score += 40;
            }
        }
    }

    let dark = modules.iter().filter(|&&module| module).count();
    let total = size * size;
    let deviation = (dark as i64 * 20 - total as i64 * 10).unsigned_abs() as u32;
    score += (deviation / total as u32) * 10;
    score
}

#[cfg(test)]
mod tests {
    use super::*;

    const WECHAT_URL: &str =
        "https://liteapp.weixin.qq.com/q/7GiQu1?qrcode=test1234567890&bot_type=3";

    fn bits_to_number(bits: &[bool]) -> u32 {
        bits.iter()
            .enumerate()
            .fold(0u32, |acc, (i, &bit)| acc | (u32::from(bit) << i))
    }

    fn format_bits_first(matrix: &QrMatrix) -> Vec<bool> {
        let mut bits = vec![false; 15];
        for (i, bit) in bits.iter_mut().enumerate().take(6) {
            *bit = matrix.get(8, i);
        }
        bits[6] = matrix.get(8, 7);
        bits[7] = matrix.get(8, 8);
        bits[8] = matrix.get(7, 8);
        for (i, bit) in bits.iter_mut().enumerate().skip(9) {
            *bit = matrix.get(14 - i, 8);
        }
        bits
    }

    fn format_bits_second(matrix: &QrMatrix) -> Vec<bool> {
        let size = matrix.size;
        let mut bits = vec![false; 15];
        for (i, bit) in bits.iter_mut().enumerate().take(8) {
            *bit = matrix.get(size - 1 - i, 8);
        }
        for (i, bit) in bits.iter_mut().enumerate().skip(8) {
            *bit = matrix.get(8, size - 15 + i);
        }
        bits
    }

    fn version_bits(matrix: &QrMatrix) -> u32 {
        let size = matrix.size;
        let mut bits = vec![false; 18];
        for (i, bit) in bits.iter_mut().enumerate() {
            let a = size - 11 + i % 3;
            let b = i / 3;
            assert_eq!(matrix.get(a, b), matrix.get(b, a));
            *bit = matrix.get(a, b);
        }
        bits_to_number(&bits)
    }

    #[test]
    fn encodes_wechat_url_with_valid_iso_structure() {
        let matrix = encode(WECHAT_URL).expect("WeChat URL fits Version 5-M");
        let size = matrix.size;
        let version = (size - 17) / 4;
        assert!((5..=6).contains(&version), "version={version}");
        assert_eq!(version, 5);
        assert_eq!(matrix.modules.len(), size * size);

        for (left, top) in [(0, 0), (size - 7, 0), (0, size - 7)] {
            for dy in 0..7 {
                for dx in 0..7 {
                    let border = dx == 0 || dx == 6 || dy == 0 || dy == 6;
                    let center = (2..=4).contains(&dx) && (2..=4).contains(&dy);
                    assert_eq!(
                        matrix.get(left + dx, top + dy),
                        border || center,
                        "finder cell ({dx},{dy}) at ({left},{top})"
                    );
                }
            }
        }
        for i in 0..8 {
            assert!(!matrix.get(7, i), "top-left vertical separator");
            assert!(!matrix.get(i, 7), "top-left horizontal separator");
        }

        for i in 8..size - 8 {
            assert_eq!(matrix.get(i, 6), i % 2 == 0, "horizontal timing at {i}");
            assert_eq!(matrix.get(6, i), i % 2 == 0, "vertical timing at {i}");
        }

        assert!(
            matrix.get(8, size - 8),
            "dark module at (8, 4*version + 9)"
        );

        let first = format_bits_first(&matrix);
        let second = format_bits_second(&matrix);
        assert_eq!(first, second, "both format copies must match");
        let raw = bits_to_number(&first) ^ FORMAT_MASK;
        let data = raw >> 10;
        assert_eq!(data >> 3, 0b00, "EC level M indicator");
        assert!((data & 0b111) < 8);
        let mut rem = data;
        for _ in 0..10 {
            rem = (rem << 1) ^ ((rem >> 9) * FORMAT_GENERATOR);
        }
        assert_eq!((data << 10) | (rem & 0x3FF), raw, "format BCH remainder");
    }

    #[test]
    fn capacity_boundaries_pick_expected_versions() {
        assert_eq!(encode("").map(|m| m.size), Some(21));
        assert_eq!(encode(&"a".repeat(14)).unwrap().size, 21);
        assert_eq!(encode(&"a".repeat(15)).unwrap().size, 25);
        assert_eq!(encode(&"a".repeat(62)).unwrap().size, 33);
        assert_eq!(encode(&"a".repeat(63)).unwrap().size, 37);

        let v10 = encode(&"a".repeat(213)).expect("213 bytes fit V10-M");
        assert_eq!(v10.size, 57);
        let version = 10u32;
        let mut rem = version;
        for _ in 0..12 {
            rem = (rem << 1) ^ ((rem >> 11) * VERSION_GENERATOR);
        }
        assert_eq!(version_bits(&v10), (version << 12) | rem);
        assert!(encode(&"a".repeat(214)).is_none());
        assert!(encode(&"a".repeat(1024)).is_none());
    }

    #[test]
    fn versions_seven_to_nine_embed_bch_version_info() {
        for (bytes, size, version) in [(122usize, 45usize, 7u32), (152, 49, 8), (180, 53, 9)] {
            let matrix = encode(&"a".repeat(bytes)).unwrap();
            assert_eq!(matrix.size, size);
            let mut rem = version;
            for _ in 0..12 {
                rem = (rem << 1) ^ ((rem >> 11) * VERSION_GENERATOR);
            }
            assert_eq!(version_bits(&matrix), (version << 12) | rem);
        }
    }

    #[test]
    fn reed_solomon_matches_iso_annex_example() {
        let data = [
            0x10u8, 0x20, 0x0C, 0x56, 0x61, 0x80, 0xEC, 0x11, 0xEC, 0x11, 0xEC, 0x11, 0xEC, 0x11,
            0xEC, 0x11,
        ];
        let expected = [0xA5u8, 0x24, 0xD4, 0xC1, 0xED, 0x36, 0xC7, 0x87, 0x2C, 0x55];
        let divisor = rs_divisor(10);
        assert_eq!(rs_remainder(&data, &divisor), expected);
    }
}
