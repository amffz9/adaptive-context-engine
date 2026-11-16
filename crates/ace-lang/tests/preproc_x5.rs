//! Deviation `X5-pp`: conditional groups whose branches each open a brace keep only their first
//! branch, so definitions after the group are still extracted (CppCorpus `AIPathfind.cpp`).

use ace_core::deviation::{self, Deviation};
use ace_lang::extract;

const SOURCE: &str = "\
int Zones::getBlockZone(int zone)
{
#if RETAIL_COMPATIBLE_CRC
\tif (zone > m_maxZone) {
#else
\tif (zone >= m_maxZone) {
#endif
\t\treturn 0;
\t}
\treturn zone;
}

int Zones::getEffectiveZone(int zone) const
{
\treturn zone + 1;
}
";

fn names() -> Vec<String> {
    extract("cpp", SOURCE, &[])
        .expect("C++ extracts")
        .symbols
        .iter()
        .map(|s| s.name.clone())
        .collect()
}

#[test]
fn definitions_after_an_unbalanced_group_are_extracted() {
    let (names, fires) = deviation::capture(|| deviation::scoped(deviation::NONE, names));
    assert!(
        names.iter().any(|n| n == "Zones::getBlockZone"),
        "{names:?}"
    );
    assert!(
        names.iter().any(|n| n == "Zones::getEffectiveZone"),
        "{names:?}"
    );
    assert!(
        fires.iter().any(|(d, _)| *d == Deviation::X5Pp),
        "{fires:?}"
    );
}

#[test]
fn compat_mode_parses_every_branch_like_the_oracle() {
    let (names, fires) = deviation::capture(|| deviation::scoped(Deviation::X5Pp.bit(), names));
    assert!(
        !names.iter().any(|n| n == "Zones::getEffectiveZone"),
        "{names:?}"
    );
    assert!(
        fires.iter().all(|(d, _)| *d != Deviation::X5Pp),
        "{fires:?}"
    );
}

#[test]
fn balanced_groups_do_not_fire() {
    let source = "#if A\nvoid f() {}\n#else\nvoid g() {}\n#endif\n";
    let (_, fires) =
        deviation::capture(|| deviation::scoped(deviation::NONE, || extract("cpp", source, &[])));
    assert!(
        fires.iter().all(|(d, _)| *d != Deviation::X5Pp),
        "{fires:?}"
    );
}
