"""Collect binary license texts from the locked dependency graph and pinned upstream sources."""
import base64
import hashlib
import json
from pathlib import Path
import subprocess
import sys


def upstream(repo, ref, filename, sha256):
    cached = Path("target/notice-cache") / sha256
    if not cached.exists():
        info = json.loads(subprocess.check_output([
            "gh", "api", f"repos/{repo}/contents/{filename}?ref={ref}"
        ]))
        data = base64.b64decode(info["content"])
        if hashlib.sha256(data).hexdigest() != sha256:
            raise ValueError(f"Unexpected license text for {repo} {ref}")
        cached.parent.mkdir(parents=True, exist_ok=True)
        cached.write_bytes(data)
    data = cached.read_bytes()
    if hashlib.sha256(data).hexdigest() != sha256:
        raise ValueError(f"Corrupt license cache for {repo}")
    return data.decode("utf-8")


# The corresponding crates omit LICENSE from their crates.io archives.
GRAMMARS = {
    "tree-sitter": "5f9cf9fb6acb1972b35ae29119ce563bb60ec097656bc4b69b9bac2d04c7a147",
    "tree-sitter-cpp": "2e0110e07abef7c2548b26ec9d6969775617ca539a0dc8dbeeb14d6452c711d1",
    "tree-sitter-html": "2e0110e07abef7c2548b26ec9d6969775617ca539a0dc8dbeeb14d6452c711d1",
    "tree-sitter-java": "52ed137b039cd9c46409bc22e89938af911c95b157feae2d040b51e6084369a7",
    "tree-sitter-json": "2e0110e07abef7c2548b26ec9d6969775617ca539a0dc8dbeeb14d6452c711d1",
    "tree-sitter-kotlin-ng": "0eea8dc45e89deeb03c7799bbbc7b4688f365fb274562f4540ecfebdea82e727",
    "tree-sitter-rust": "31d5b6f4243d5c7c6e1c4ebbbb9f6407bd1457a08bcc4f706521710341acba36",
    "tree-sitter-svelte-ng": "0eea8dc45e89deeb03c7799bbbc7b4688f365fb274562f4540ecfebdea82e727",
    "tree-sitter-typescript": "49bf33cf78ef5897e4e161ce1517df7de1ae5042a65b6bcfd44401e0fc606559"
}


def collect(target):
    meta = json.loads(subprocess.check_output([
        "cargo", "metadata", "--locked", "--format-version", "1", "--filter-platform", target
    ]))
    rows = subprocess.check_output([
        "cargo", "tree", "--locked", "--target", target, "-e", "normal",
        "-p", "ace-cli", "--prefix", "none", "--format", "{p}"
    ]).decode().splitlines()
    wanted = {tuple(row.split()[:2]) for row in rows}
    for pkg in meta["packages"]:
        name, version = pkg["name"], pkg["version"]
        if (name, "v" + version) not in wanted or pkg["source"] is None and name.startswith("ace-"):
            continue
        root = Path(pkg["manifest_path"]).parent
        yield f"\n=== {name} {version} ===\n"
        files = sorted(p for p in root.iterdir() if p.is_file() and
                       p.name.lower().startswith(("licen", "copying", "notice", "copyright", "unlicense")))
        if not files:
            repo = pkg["repository"].split("github.com/")[1]
            ref = json.loads((root / ".cargo_vcs_info.json").read_bytes())["git"]["sha1"]
            yield upstream(repo, ref, "LICENSE", GRAMMARS[name])
        for path in files:
            yield path.read_text(encoding="utf-8")
        if name == "ort-sys":
            if "ms@1.31.0/" not in (root / "build/download/dist.tsv").read_text(encoding="utf-8"):
                raise ValueError("Review ONNX Runtime notices before upgrading")
            yield "\n=== Microsoft ONNX Runtime 1.31.0 ===\n"
            for file, digest in {
                "LICENSE": "2f07c72751aed99790b8a4869cf2311df85a860b22ded05fa22803587a48922c",
                "ThirdPartyNotices.txt": "143764b952fdb1a7c69ce653bfba74a7744d6a8a573bfb73e235fba356c83de3"
            }.items():
                yield upstream("microsoft/onnxruntime", "v1.31.0", file, digest)


def check_paths(executable):
    # Native libraries can include UTF-16 assertion paths even with Rust path remapping.
    data = executable.read_bytes().lower()
    for home in {str(Path.home()), Path.home().as_posix()}:
        for encoding in ("utf-8", "utf-16le"):
            if home.encode(encoding).lower() in data:
                raise ValueError("Personal home directory embedded in binary. "
                                 "Build with a neutral CARGO_HOME and remap source paths.")


if __name__ == "__main__":
    target, output = sys.argv[1:]
    stage = Path(output).parent
    check_paths(stage / ("ace.exe" if "windows" in target else "ace"))
    Path(output).write_bytes("\n".join(collect(target)).encode("utf-8"))
