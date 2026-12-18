//! The projection of a host text for one region language: same length in UTF-16 units, the
//! regions kept where they are, everything else blank, plus the separators that keep regions apart.

use super::{Region, RegionSort};

const SPACE: u16 = b' ' as u16;
const OPEN: u16 = b'(' as u16;
const CLOSE: u16 = b')' as u16;

/// `\n`, `\r`, U+2028 and U+2029 stay where they are, so lines and columns do not move.
fn is_line_break(unit: u16) -> bool {
    matches!(unit, 0x0A | 0x0D | 0x2028 | 0x2029)
}

/// A unit that may be overwritten with a one-unit separator: not a line break and not half of a
/// surrogate pair.
fn rewritable(unit: u16) -> bool {
    !is_line_break(unit) && !(0xD800..=0xDFFF).contains(&unit)
}

/// Projects `units` for `regions` (all of one language, not overlapping). Fragments are wrapped in
/// parentheses written over the nearest rewritable characters before and after them (the `{` and
/// `}` around them, or the blank before and after a block-tag argument), so markup code is always
/// an expression; a fragment with nothing rewritable around it is left out. After each region the
/// first blank unit before the next region becomes `statement_end`, when there is one.
/// `erased` spans (inside regions) are blanked after the regions are copied.
pub(super) fn project(
    units: &[u16],
    regions: &[Region],
    erased: &[(usize, usize)],
    statement_end: Option<u16>,
) -> String {
    let mut out: Vec<u16> = units
        .iter()
        .map(|&unit| if is_line_break(unit) { unit } else { SPACE })
        .collect();
    let mut sorted = regions.to_vec();
    sorted.sort_by_key(|region| region.start);
    // The written span of each kept region, wrapping parentheses included.
    let mut written: Vec<(usize, usize)> = Vec::new();
    for (index, region) in sorted.iter().enumerate() {
        let (start, end) = (region.start.min(units.len()), region.end.min(units.len()));
        if region.sort == RegionSort::Fragment {
            let floor = written.last().map_or(0, |&(_, last)| last);
            let ceiling = sorted
                .get(index + 1)
                .map_or(units.len(), |next| next.start.min(units.len()));
            // A fragment can start a line (the grammar skips the line break after `{`), so the
            // nearest rewritable character is looked for, not just the one beside it.
            let open = (floor..start).rev().find(|&at| rewritable(units[at]));
            let close = (end..ceiling).find(|&at| rewritable(units[at]));
            let (Some(open), Some(close)) = (open, close) else {
                continue;
            };
            out[open] = OPEN;
            out[start..end].copy_from_slice(&units[start..end]);
            out[close] = CLOSE;
            written.push((open, close + 1));
        } else {
            out[start..end].copy_from_slice(&units[start..end]);
            written.push((start, end));
        }
    }
    for &(start, end) in erased {
        for at in start.min(out.len())..end.min(out.len()) {
            if !is_line_break(out[at]) {
                out[at] = SPACE;
            }
        }
    }
    if let Some(separator) = statement_end {
        for (index, &(_, end)) in written.iter().enumerate() {
            let limit = written
                .get(index + 1)
                .map_or(out.len(), |&(start, _)| start);
            if let Some(at) = (end..limit).find(|&at| out[at] == SPACE && rewritable(units[at])) {
                out[at] = separator;
            }
        }
    }
    String::from_utf16_lossy(&out)
}
