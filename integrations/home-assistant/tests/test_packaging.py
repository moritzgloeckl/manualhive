"""Packaging: the manifest, HACS metadata and translations stay consistent."""

from __future__ import annotations

import json
from pathlib import Path
import re
import subprocess
import zipfile

ROOT = Path(__file__).resolve().parents[3]
INTEGRATION = ROOT / "integrations/home-assistant/custom_components/manualhive"


def _keys(tree: dict, prefix: str = "") -> set[str]:
    out = set()
    for k, v in tree.items():
        if isinstance(v, dict):
            out |= _keys(v, f"{prefix}{k}.")
        else:
            out.add(f"{prefix}{k}")
    return out


def _version() -> str:
    cargo = (ROOT / "Cargo.toml").read_text()
    return re.search(r'^version = "([^"]+)"', cargo, re.MULTILINE).group(1)


def test_manifest_version_matches_the_server() -> None:
    manifest = json.loads((INTEGRATION / "manifest.json").read_text())
    assert manifest["version"] == _version()
    assert manifest["domain"] == "manualhive"
    assert manifest["config_flow"] is True
    assert manifest["requirements"] == []
    assert manifest["iot_class"] == "local_polling"


def test_hacs_finds_the_same_manifest() -> None:
    # HACS reads custom_components/<domain>/manifest.json at the repository
    # root and installs the release's manualhive.zip.
    stub = ROOT / "custom_components/manualhive/manifest.json"
    assert stub.read_bytes() == (INTEGRATION / "manifest.json").read_bytes()
    hacs = json.loads((ROOT / "hacs.json").read_text())
    assert hacs["zip_release"] is True
    assert hacs["filename"] == "manualhive.zip"
    assert re.fullmatch(r"\d{4}\.\d+\.\d+", hacs["homeassistant"])


def test_translations_have_the_same_keys() -> None:
    en = json.loads((INTEGRATION / "translations/en.json").read_text())
    de = json.loads((INTEGRATION / "translations/de.json").read_text())
    assert _keys(en) == _keys(de)
    # Every translation key used in the code exists.
    code = "\n".join(p.read_text() for p in INTEGRATION.glob("*.py"))
    for key in re.findall(r'translation_key="([a-z_]+)"', code):
        assert key in en["exceptions"] or any(
            key in en["entity"][platform] for platform in en["entity"]
        ), key


def test_the_release_zip_has_the_integration_and_the_card(tmp_path: Path) -> None:
    out = tmp_path / "manualhive.zip"
    subprocess.run(
        [str(ROOT / "scripts/ha-integration-zip.sh"), str(out), _version()],
        check=True,
        capture_output=True,
    )
    with zipfile.ZipFile(out) as z:
        names = set(z.namelist())
        manifest = json.loads(z.read("manifest.json"))
    assert {
        "manifest.json",
        "__init__.py",
        "config_flow.py",
        "manualhive-card.js",
        "translations/de.json",
        "LICENSE",
    } <= names
    assert not any("__pycache__" in n or n.endswith(".pyc") for n in names)
    assert manifest["version"] == _version()
    # The script refuses a version the manifest does not have.
    wrong = subprocess.run(
        [str(ROOT / "scripts/ha-integration-zip.sh"), str(out), "9.9.9"],
        check=False,
        capture_output=True,
    )
    assert wrong.returncode != 0


def test_the_card_version_matches_the_manifest() -> None:
    card = (ROOT / "integrations/home-assistant/card/manualhive-card.js").read_text()
    version = re.search(r"^const CARD_VERSION = '([^']+)';$", card, re.MULTILINE).group(1)
    assert version == _version()


def test_the_zip_script_refuses_a_card_with_another_version(tmp_path: Path) -> None:
    # A copy of the repository's relevant files with a changed card.
    repo = tmp_path / "repo"
    (repo / "scripts").mkdir(parents=True)
    (repo / "scripts/ha-integration-zip.sh").write_bytes(
        (ROOT / "scripts/ha-integration-zip.sh").read_bytes()
    )
    (repo / "scripts/ha-integration-zip.sh").chmod(0o755)
    (repo / "LICENSE").write_bytes((ROOT / "LICENSE").read_bytes())
    for rel in ["custom_components/manualhive/manifest.json"]:
        (repo / rel).parent.mkdir(parents=True)
        (repo / rel).write_bytes((ROOT / rel).read_bytes())
    integration = repo / "integrations/home-assistant/custom_components/manualhive"
    integration.mkdir(parents=True)
    (integration / "manifest.json").write_bytes((INTEGRATION / "manifest.json").read_bytes())
    card = repo / "integrations/home-assistant/card/manualhive-card.js"
    card.parent.mkdir(parents=True)
    card.write_text("const CARD_VERSION = '0.0.1';\n")
    run = subprocess.run(
        [str(repo / "scripts/ha-integration-zip.sh"), str(tmp_path / "out.zip")],
        check=False,
        capture_output=True,
        text=True,
    )
    assert run.returncode != 0
    assert "CARD_VERSION" in run.stderr


def test_a_branch_install_gets_a_stub_that_says_so() -> None:
    # HACS installs releases only; a branch download gets the root folder,
    # whose __init__.py logs why and refuses to set up.
    stub = (ROOT / "custom_components/manualhive/__init__.py").read_text()
    assert "_LOGGER.error(MESSAGE)" in stub
    assert "return False" in stub
    assert "release" in stub
    stub_dir = ROOT / "custom_components/manualhive"
    assert sorted(p.name for p in stub_dir.iterdir() if p.name != "__pycache__") == [
        "README.md",
        "__init__.py",
        "manifest.json",
    ]
