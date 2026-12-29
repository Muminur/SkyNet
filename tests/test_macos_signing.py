"""scripts/ci/macos_signing.py: all six secrets, none, or an error; the keychain
is always deleted; no secret on a command line or in what is printed.

`security` is a stand-in that keeps what it was told. The last tests run the
real one on a Mac, with a certificate made for the test that nobody trusts."""

from __future__ import annotations

import base64
import importlib.util
import os
import re
import shutil
import signal
import subprocess
import sys
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[1]
spec = importlib.util.spec_from_file_location("macos_signing", ROOT / "scripts" / "ci" / "macos_signing.py")
tool = importlib.util.module_from_spec(spec)
spec.loader.exec_module(tool)

TEAM = "TESTTEAM01"
SIGN_ID = f"Developer ID Application: SkyNet Test ({TEAM})"
# Not like a real key: only its first line is looked at here.
P8 = b"-----BEGIN PRIVATE KEY-----\nmade up for a test\n-----END PRIVATE KEY-----\n"
SECRETS = {
    "MACOS_CERT_P12_BASE64": base64.b64encode(b"a made-up certificate").decode(),
    "MACOS_CERT_PASSWORD": "made-up.password",
    "MACOS_SIGN_ID": SIGN_ID,
    "MACOS_NOTARY_KEY_P8_BASE64": base64.b64encode(P8).decode(),
    "MACOS_NOTARY_KEY_ID": "MADEUPKEY1",
    "MACOS_NOTARY_ISSUER_ID": "00000000-made-up-issuer",
}
LOGIN = "/Users/Shared/login.keychain-db"
READS = "SKYNET_SIGN_ID SKYNET_NOTARY_PROFILE SKYNET_NOTARY_KEY SKYNET_NOTARY_KEY_ID SKYNET_NOTARY_ISSUER".split()


class Security:
    """macOS's `security -i`: it reads commands and always ends with 0."""

    def __init__(self) -> None:
        self.input: list[str] = []
        self.search = [LOGIN]
        self.holds = SIGN_ID
        self.files_at_import: dict[str, int] = {}

    def __call__(self, *commands: str) -> str:
        out = []
        for line in commands:
            self.input.append(line)
            verb, paths = line.split()[0], [p for p in line.split('"')[1::2]]
            if verb == "create-keychain":
                Path(paths[0]).write_text("keychain")
            elif verb == "delete-keychain":
                Path(paths[0]).unlink()
            elif verb == "import":
                work = Path(paths[0]).parent
                self.files_at_import = {p.name: p.stat().st_mode & 0o777 for p in [work, *work.iterdir()]}
                assert Path(paths[0]).read_bytes() == b"a made-up certificate"
            elif verb == "find-identity":
                out.append(f'  1) 0123 "{self.holds}" (CSSMERR_TP_NOT_TRUSTED)')
            elif verb == "list-keychains" and " -s" in line:
                self.search = paths
            elif verb == "list-keychains":
                out += [f'    "{p}"' for p in self.search]
        return "\n".join(out)


@pytest.fixture
def mac(tmp_path, monkeypatch):
    monkeypatch.setenv("RUNNER_TEMP", str(tmp_path))
    monkeypatch.setenv("GITHUB_OUTPUT", str(tmp_path / "output"))
    for name in (*tool.NAMES, *READS):
        monkeypatch.delenv(name, raising=False)
    fake = Security()
    monkeypatch.setattr(tool, "security", fake)
    # A run that publishes, once packaging/macos/team-id names the team.
    monkeypatch.setenv("PUBLISH", "true")
    monkeypatch.setattr(tool, "expected_team", lambda: TEAM)
    # signal.signal() would outlive the test.
    monkeypatch.setattr(tool.signal, "signal", lambda *a: None)
    return fake


@pytest.fixture
def secrets(monkeypatch):
    for name, value in SECRETS.items():
        monkeypatch.setenv(name, value)


def build(tmp_path: Path, then: str = "") -> int:
    """A build that writes down what it was given."""
    code = (
        "import json, os, sys; from pathlib import Path\n"
        "key = os.environ.get('SKYNET_NOTARY_KEY')\n"
        "Path(sys.argv[1]).write_text(json.dumps({**os.environ, 'p8': key and Path(key).read_text(),"
        " 'there': sorted(p.name for p in Path(os.environ['RUNNER_TEMP'], 'skynet-signing').glob('*'))}))\n"
    )
    return tool.main(["run", "--", sys.executable, "-c", code + then, str(tmp_path / "seen.json")])


def seen(tmp_path: Path) -> dict:
    import json

    return json.loads((tmp_path / "seen.json").read_text())


def gone(tmp_path: Path, mac: Security) -> bool:
    return not (tmp_path / "skynet-signing").exists() and mac.search == [LOGIN]


def test_all_six_secrets_sign_and_notarize(tmp_path, mac, secrets):
    assert build(tmp_path) == 0
    got = seen(tmp_path)
    assert got["SKYNET_SIGN_ID"] == SIGN_ID and got["p8"] == P8.decode()
    assert (got["SKYNET_NOTARY_KEY_ID"], got["SKYNET_NOTARY_ISSUER"]) == ("MADEUPKEY1", "00000000-made-up-issuer")
    assert got["there"] == ["notary.p8", "signing.keychain-db"], "the certificate's file is not needed any more"
    assert not set(tool.NAMES) & set(got), "the build gets only what it reads"
    assert (tmp_path / "output").read_text() == f"signature=developer-id\nteam_id={TEAM}\n"
    assert gone(tmp_path, mac)
    # What build_dmg.sh makes of it.
    sys.path.insert(0, str(ROOT / "scripts"))
    try:
        import dmg_brain
    finally:
        sys.path.pop(0)
    assert dmg_brain.plan({k: got[k] for k in READS})["mode"] == "notarize"


@pytest.mark.parametrize("publish", ["true", "false", None])
def test_no_secret_is_an_ad_hoc_build(tmp_path, mac, monkeypatch, publish):
    monkeypatch.setattr(tool, "expected_team", lambda: "" if publish == "true" else TEAM)
    monkeypatch.delenv("PUBLISH") if publish is None else monkeypatch.setenv("PUBLISH", publish)
    assert build(tmp_path) == 0
    assert [seen(tmp_path)[name] for name in READS] == [""] * 5
    assert (tmp_path / "output").read_text() == "signature=adhoc\nteam_id=\n"
    assert mac.input == []


def test_a_release_never_goes_back_to_unsigned_silently(tmp_path, mac, capsys):
    """The team is in the file, and the secrets are gone."""
    assert build(tmp_path) == 1
    said = capsys.readouterr().out
    assert "would be signed by nobody" in said and f"team-id says {TEAM}" in said
    assert not (tmp_path / "seen.json").exists() and not (tmp_path / "output").exists()


@pytest.mark.parametrize("want", ["", "OTHERTEAM1"])
def test_only_the_team_in_the_file_signs_a_release(tmp_path, mac, secrets, monkeypatch, capsys, want):
    monkeypatch.setattr(tool, "expected_team", lambda: want)
    assert build(tmp_path) == 1
    said = capsys.readouterr().out
    assert f"signed by the team {TEAM}" in said and f"says {want or 'nobody'}" in said
    assert not (tmp_path / "seen.json").exists() and mac.input == []


@pytest.mark.parametrize("publish", ["false", "", None])
def test_the_secrets_are_refused_in_a_run_that_does_not_publish(tmp_path, mac, secrets, monkeypatch, capsys, publish):
    monkeypatch.delenv("PUBLISH") if publish is None else monkeypatch.setenv("PUBLISH", publish)
    assert build(tmp_path) == 1
    assert "only for a run that publishes" in capsys.readouterr().out
    assert not (tmp_path / "seen.json").exists() and mac.input == []


def test_the_team_file_has_one_team_or_none(tmp_path):
    file = tmp_path / tool.TEAM_FILE
    file.parent.mkdir(parents=True)
    for text, team in (("", ""), ("# why\n\n", ""), (f"# why\n{TEAM}\n", TEAM), (f"  {TEAM}  ", TEAM)):
        file.write_text(text)
        assert tool.expected_team(tmp_path) == team
    for text in ("testteam01", "SHORT", f"{TEAM}\nOTHERTEAM1", f"{TEAM} # ours"):
        file.write_text(text)
        with pytest.raises(tool.Refused):
            tool.expected_team(tmp_path)
    file.unlink()
    with pytest.raises(OSError):  # gone is not "none yet"
        tool.expected_team(tmp_path)
    tool.expected_team(ROOT)  # the real one can be read


@pytest.mark.parametrize("missing", tool.NAMES)
@pytest.mark.parametrize("how", ["not there", "empty", "blank"])
def test_five_of_six_secrets_stop_the_build(tmp_path, mac, secrets, monkeypatch, capsys, missing, how):
    if how == "not there":
        monkeypatch.delenv(missing)
    else:
        monkeypatch.setenv(missing, "" if how == "empty" else " \n")
    assert build(tmp_path) == 1
    said = capsys.readouterr().out
    assert f"incomplete, missing: {missing}. Set all six or none." in said
    assert not (tmp_path / "seen.json").exists() and mac.input == []


@pytest.mark.parametrize("only", tool.NAMES)
def test_one_of_six_secrets_stops_the_build(tmp_path, mac, monkeypatch, only):
    monkeypatch.setenv(only, SECRETS[only])
    assert build(tmp_path) == 1
    assert not (tmp_path / "seen.json").exists()


@pytest.mark.parametrize(
    "name, value, why",
    [
        ("MACOS_CERT_P12_BASE64", "not*base64", "MACOS_CERT_P12_BASE64 is not base64"),
        ("MACOS_NOTARY_KEY_P8_BASE64", "not*base64", "MACOS_NOTARY_KEY_P8_BASE64 is not base64"),
        ("MACOS_NOTARY_KEY_P8_BASE64", "aGVsbG8=", "is not the base64 of a .p8"),
        ("MACOS_SIGN_ID", "Apple Development: Somebody (TESTTEAM01)", "MACOS_SIGN_ID is not like"),
        ("MACOS_SIGN_ID", f'{SIGN_ID}" -x "', "MACOS_SIGN_ID is not like"),
        ("MACOS_CERT_PASSWORD", 'with"quote', "MACOS_CERT_PASSWORD may have"),
        ("MACOS_CERT_PASSWORD", "two\ndelete-keychain x", "MACOS_CERT_PASSWORD may have"),
    ],
)
def test_a_value_that_cannot_be_right_stops_the_build(tmp_path, mac, secrets, monkeypatch, capsys, name, value, why):
    monkeypatch.setenv(name, value)
    assert build(tmp_path) == 1
    said = capsys.readouterr().out
    assert why in said and value not in said
    assert not (tmp_path / "seen.json").exists()
    assert not [c for c in mac.input if not c.startswith("list-keychains")] and gone(tmp_path, mac)


def test_a_certificate_that_did_not_get_in_stops_the_build(tmp_path, mac, secrets, capsys):
    """`security -i` says nothing about it: a wrong password looks the same."""
    mac.holds = "Somebody else"
    assert build(tmp_path) == 1
    assert "the certificate did not get into the keychain" in capsys.readouterr().out
    assert not (tmp_path / "seen.json").exists() and gone(tmp_path, mac)


def test_the_keychain_is_deleted_when_the_build_fails_or_is_stopped(tmp_path, mac, secrets, monkeypatch):
    assert build(tmp_path, "sys.exit(3)") == 3
    assert "signing.keychain-db" in seen(tmp_path)["there"] and gone(tmp_path, mac)
    # A cancelled step: the handler that main() sets raises SystemExit.
    handlers = {}
    monkeypatch.setattr(tool.signal, "signal", handlers.__setitem__)

    def stopped(*a, **kw):
        assert (tmp_path / "skynet-signing" / "signing.keychain-db").exists()
        handlers[signal.SIGTERM](signal.SIGTERM, None)

    monkeypatch.setattr(tool.subprocess, "run", stopped)
    with pytest.raises(SystemExit):
        build(tmp_path)
    assert gone(tmp_path, mac)


def test_cleanup_deletes_what_a_killed_run_left(tmp_path, mac, secrets, capsys):
    tool.prepare(SECRETS, tool.folder())
    assert not gone(tmp_path, mac)
    assert build(tmp_path) == 1, "never into a folder that is there already"
    assert "is there already" in capsys.readouterr().out
    assert tool.main(["cleanup"]) == 0
    assert gone(tmp_path, mac) and "delete-keychain" in mac.input[-1]
    assert tool.main(["cleanup"]) == 0, "nothing to do is no error"


def test_no_secret_is_printed_or_on_a_command_line(tmp_path, monkeypatch, capfd):
    commands = []
    fake = Security()

    def run(command, **kw):
        commands.append(command)
        if command[0] == tool.SECURITY:
            text = fake(*kw["input"].splitlines())
            return subprocess.CompletedProcess(command, 0, text, "")
        return subprocess.CompletedProcess(command, 0)

    monkeypatch.setenv("RUNNER_TEMP", str(tmp_path))
    monkeypatch.setenv("PUBLISH", "true")
    monkeypatch.setattr(tool, "expected_team", lambda: TEAM)
    monkeypatch.delenv("GITHUB_OUTPUT", raising=False)
    monkeypatch.setattr(tool.signal, "signal", lambda *a: None)
    monkeypatch.setattr(tool.subprocess, "run", run)
    for name, value in SECRETS.items():
        monkeypatch.setenv(name, value)
    assert tool.main(["run", "--", "make", "dmg"]) == 0
    assert {tuple(c) for c in commands} == {("/usr/bin/security", "-i"), ("make", "dmg")}
    said = capfd.readouterr()
    assert not [name for name, value in SECRETS.items() if value in said.out + said.err]
    assert any(SECRETS["MACOS_CERT_PASSWORD"] in line for line in fake.input), "it went in here"


@pytest.mark.skipif(os.name == "nt", reason="POSIX permission bits")
def test_the_files_are_for_this_user_only(tmp_path, mac, secrets):
    assert build(tmp_path) == 0
    modes = {k: v for k, v in mac.files_at_import.items() if k != "signing.keychain-db"}  # made by the stand-in
    assert modes == {"skynet-signing": 0o700, "certificate.p12": 0o600, "notary.p8": 0o600}


# ---------------------------------------------------------------- the real tools
on_a_mac = pytest.mark.skipif(sys.platform != "darwin", reason="needs macOS security and codesign")
# They change the list of keychains while they run: never on somebody's own Mac.
on_githubs_mac = pytest.mark.skipif(
    sys.platform == "darwin" and os.environ.get("GITHUB_ACTIONS") != "true",
    reason="changes the user's list of keychains: only on GitHub's machines",
)


@pytest.fixture
def real(tmp_path, monkeypatch):
    """The real `security`, and a certificate with the name of a Developer ID that no Mac trusts."""
    monkeypatch.setenv("RUNNER_TEMP", str(tmp_path))
    monkeypatch.setenv("GITHUB_OUTPUT", str(tmp_path / "output"))
    monkeypatch.setenv("PUBLISH", "true")
    monkeypatch.setattr(tool, "expected_team", lambda: TEAM)
    monkeypatch.setattr(tool.signal, "signal", lambda *a: None)
    config = tmp_path / "test.cnf"
    config.write_text(
        "[req]\ndistinguished_name=dn\nx509_extensions=ext\nprompt=no\n"
        f"[dn]\nCN={SIGN_ID}\n[ext]\nbasicConstraints=critical,CA:false\n"
        "keyUsage=critical,digitalSignature\nextendedKeyUsage=critical,codeSigning\n"
    )
    key, cert, p12 = (str(tmp_path / n) for n in ("key.pem", "cert.pem", "test.p12"))
    # macOS's own (LibreSSL): `security` reads the .p12 that it writes.
    openssl = "/usr/bin/openssl"
    new = [openssl, "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1", "-config", str(config)]
    subprocess.run([*new, "-keyout", key, "-out", cert], check=True, capture_output=True)
    export = [openssl, "pkcs12", "-export", "-inkey", key, "-in", cert, "-name", SIGN_ID, "-out", p12]
    subprocess.run([*export, "-passout", "pass:made-up.password"], check=True, capture_output=True)
    values = SECRETS | {"MACOS_CERT_P12_BASE64": base64.b64encode(Path(p12).read_bytes()).decode()}
    for name, value in values.items():
        monkeypatch.setenv(name, value)
    yield
    tool.main(["cleanup"])


def identities() -> str:
    return subprocess.run(["/usr/bin/security", "find-identity"], capture_output=True, text=True).stdout


@on_a_mac
@on_githubs_mac
def test_on_a_real_mac_the_build_can_sign_and_nothing_is_left(tmp_path, real):
    before = tool.keychains()
    assert before
    program = tmp_path / "program"
    shutil.copy("/bin/ls", program)
    script = (
        'codesign --force --options runtime --timestamp=none --sign "$SKYNET_SIGN_ID" "$1" && security find-identity'
    )
    assert tool.main(["run", "--", "/bin/sh", "-c", script, "sh", str(program)]) == 0
    shown = subprocess.run(["codesign", "-dvv", str(program)], capture_output=True, text=True).stderr
    assert f"Authority={SIGN_ID}" in shown and "runtime" in shown
    assert tool.keychains() == before and SIGN_ID not in identities()
    assert not (tmp_path / "skynet-signing").exists()


@on_a_mac
@on_githubs_mac
def test_on_a_real_mac_a_wrong_password_stops_the_build(tmp_path, real, monkeypatch, capsys):
    before = tool.keychains()
    monkeypatch.setenv("MACOS_CERT_PASSWORD", "another")
    assert tool.main(["run", "--", "/usr/bin/touch", str(tmp_path / "built")]) == 1
    assert "did not get into the keychain" in capsys.readouterr().out
    assert not (tmp_path / "built").exists() and tool.keychains() == before


def rule(team: str) -> str:
    """The requirement as scripts/check_dmg.sh writes it."""
    text = (ROOT / "scripts" / "check_dmg.sh").read_text(encoding="utf-8")
    (line,) = [line for line in text.splitlines() if line.startswith("  RULE=")]
    return line.removeprefix('  RULE="').removesuffix('"').replace('\\"', '"').replace("$SKYNET_EXPECT_TEAM", team)


def satisfies(path: Path, team: str) -> bool:
    command = ["codesign", "--verify", "--strict", f"-R={rule(team)}", str(path)]
    return subprocess.run(command, capture_output=True).returncode == 0


@on_a_mac
@on_githubs_mac
def test_on_a_real_mac_the_check_tells_a_developer_id_from_a_self_made_one(tmp_path, real):
    """A real Developer ID passes for its own team only. The self-made certificate
    has the right name, and is refused."""
    program = tmp_path / "program"
    shutil.copy("/bin/ls", program)
    sign = 'codesign --force --timestamp=none --sign "$SKYNET_SIGN_ID" "$1"'
    assert tool.main(["run", "--", "/bin/sh", "-c", sign, "sh", str(program)]) == 0
    assert subprocess.run(["codesign", "--verify", "--strict", str(program)]).returncode == 0
    assert not satisfies(program, TEAM)
    # A program of somebody else on GitHub's machine, whoever that is.
    for app in sorted(Path("/Applications").glob("*.app")):
        shown = subprocess.run(["codesign", "-dvv", str(app)], capture_output=True, text=True).stderr
        name = re.search(r"^Authority=Developer ID Application: .*\(([A-Z0-9]{10})\)$", shown, re.M)
        if name and satisfies(app, name.group(1)):
            assert not satisfies(app, TEAM)
            return
    pytest.fail("no app with a Developer ID here to try the rule on")
