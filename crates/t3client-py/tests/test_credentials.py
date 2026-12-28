import json
import os
import stat
from typing import TYPE_CHECKING

from pyt3client import (
    CredentialStore,
    StoreError,
    T3Credentials,
    T3NativeCredentials,
    default_alias,
    select_sign_in,
)
import pytest

from .conftest import EXPIRES


if TYPE_CHECKING:
    from pathlib import Path


MCP = T3Credentials(
    base_url="http://t3.test",
    environment_id="env-1",
    access_token="mcp-token",
    expires_at=EXPIRES,
    scopes=["orchestration:read"],
    access="auto",
    client_id="client-1",
)
NATIVE = T3NativeCredentials(
    base_url="http://t3.test", access_token="native-token", expires_at=EXPIRES, scopes=["a"]
)


def test_the_file_is_that_of_pyt3client(config_home: Path) -> None:
    store = CredentialStore()
    assert store.path == config_home / "pyt3client" / "credentials.json"
    assert store.load() == {}
    store.save({"home": MCP})
    store.update_native("home", NATIVE)
    if os.name == "posix":
        assert stat.S_IMODE(store.path.stat().st_mode) == 0o600
    saved = json.loads(store.path.read_text())
    assert saved["version"] == 1
    assert saved["environments"]["home"]["access_token"] == "mcp-token"
    assert saved["native"]["home"]["access_token"] == "native-token"

    loaded = store.load()["home"]
    assert (loaded.access_token, loaded.access) == ("mcp-token", "auto")
    assert loaded.expires_at == EXPIRES
    assert store.load_native()["home"].environment_id is None


def test_the_two_kinds_are_kept_apart(tmp_path: Path) -> None:
    store = CredentialStore(tmp_path / "sign-ins.json")
    store.save_native({"box": NATIVE})
    store.update("home", MCP)
    assert (list(store.load()), list(store.load_native())) == (["home"], ["box"])
    store.update("home", None)
    assert store.load() == {}
    assert list(store.load_native()) == ["box"]


def test_a_broken_file_raises(tmp_path: Path) -> None:
    path = tmp_path / "credentials.json"
    path.write_text('{"version": 1, "environments": {"home": {"access_token": "s3cret"}}}')
    with pytest.raises(StoreError) as error:
        CredentialStore(path).load()
    assert "s3cret" not in str(error.value)


def test_a_sign_in_is_selected() -> None:
    assert select_sign_in({"home": MCP}) == ("home", MCP)
    assert select_sign_in({"home": 1, "work": 2}, "work") == ("work", 2)
    with pytest.raises(StoreError, match="home, work"):
        select_sign_in({"home": 1, "work": 2})
    with pytest.raises(StoreError):
        select_sign_in({}, "home")


def test_default_alias() -> None:
    assert default_alias("My Box!", "http://t3.test") == "my-box"
    assert default_alias("", "http://t3.test:3773") == "t3.test"
