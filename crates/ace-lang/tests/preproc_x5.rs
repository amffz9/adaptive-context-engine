//! Conditional groups whose branches each open a brace keep only their first
//! branch, so definitions after the group are still extracted (CppCorpus `AIPathfind.cpp`).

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
    let names = names();
    assert!(
        names.iter().any(|n| n == "Zones::getBlockZone"),
        "{names:?}"
    );
    assert!(
        names.iter().any(|n| n == "Zones::getEffectiveZone"),
        "{names:?}"
    );
}

#[test]
fn balanced_groups_keep_every_branch() {
    let source = "#if A\nvoid f() {}\n#else\nvoid g() {}\n#endif\n";
    let names: Vec<String> = extract("cpp", source, &[])
        .expect("C++ extracts")
        .symbols
        .iter()
        .map(|s| s.name.clone())
        .collect();
    assert!(names.iter().any(|n| n == "f"), "{names:?}");
    assert!(names.iter().any(|n| n == "g"), "{names:?}");
}
