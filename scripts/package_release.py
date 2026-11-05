"""Package one native release executable and produce its SHA-256 checksum."""
import hashlib
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import zipfile


def package(target, tag):
    if not re.fullmatch(r"[A-Za-z0-9_-]+", target) or not re.fullmatch(r"v\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?", tag):
        raise ValueError("Expected a target triple and a version tag")
    root = Path(__file__).resolve().parents[1]
    name = "clash-shell.exe" if "windows" in target else "clash-shell"
    binary = root / "target" / target / "release" / name
    version = subprocess.check_output([str(binary), "--version"], text=True).strip()
    if version != f"clash-shell {tag[1:]}":
        raise ValueError(f"Executable version differs from release: {version}")
    stem = f"clash-shell-{tag}-{target}"
    output = root / "dist"
    output.mkdir(exist_ok=True)
    archive = output / (stem + (".zip" if "windows" in target else ".tar.gz"))
    with tempfile.TemporaryDirectory(prefix="clash-shell-package-") as temporary:
        folder = Path(temporary) / stem
        folder.mkdir()
        shutil.copy2(binary, folder / name)
        (folder / name).chmod(0o755)
        for filename in ("README.md", "LICENSE"):
            shutil.copy2(root / filename, folder / filename)
        if "windows" in target:
            with zipfile.ZipFile(archive, "w", compression=zipfile.ZIP_DEFLATED) as bundle:
                for file in sorted(folder.iterdir()):
                    bundle.write(file, f"{stem}/{file.name}")
        else:
            with tarfile.open(archive, "w:gz") as bundle:
                bundle.add(folder, arcname=stem)
    checksum = hashlib.sha256(archive.read_bytes()).hexdigest()
    Path(str(archive) + ".sha256").write_text(
        f"{checksum}  {archive.name}\n", encoding="ascii", newline="\n"
    )
    print(f"Packaged {archive.name}")


if __name__ == "__main__":
    package(*sys.argv[1:])
