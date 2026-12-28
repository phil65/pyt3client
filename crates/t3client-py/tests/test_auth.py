from datetime import UTC, datetime, timedelta, timezone

from pyt3client import (
    T3AuthError,
    T3Client,
    T3ConnectionError,
    T3Credentials,
    T3NativeClient,
    T3NativeCredentials,
    fetch_descriptor,
    pair,
    revoke,
    sign_in_native,
)
import pytest

from .conftest import EXPIRES, NATIVE_TOKEN, TOKEN, Environment


async def test_pair_and_revoke(environment: Environment) -> None:
    credentials = await pair(environment.url, "GOOD", access="read-only", client_name="mine")
    assert credentials.base_url == environment.url
    assert credentials.environment_id == "env-1"
    assert credentials.access_token == TOKEN
    assert credentials.access == "read-only"
    assert credentials.scopes == ["orchestration:read"]
    left = credentials.expires_at - datetime.now(UTC)
    assert timedelta(minutes=59) < left <= timedelta(hours=1)
    assert not credentials.is_expired

    assert await revoke(credentials.base_url, credentials.access_token, environment_id="env-1")
    assert environment.revoked == [TOKEN]


async def test_a_refused_code_raises(environment: Environment) -> None:
    with pytest.raises(T3AuthError, match="not valid"):
        await pair(environment.url, "WRONG")
    with pytest.raises(T3AuthError, match="refused"):
        await sign_in_native(environment.url, "WRONG")


async def test_native_sign_in(environment: Environment) -> None:
    credentials = await sign_in_native(environment.url, "GOOD")
    assert (credentials.access_token, credentials.scopes) == (NATIVE_TOKEN, ["a", "b"])
    assert credentials.environment_id == "env-1"
    assert (await sign_in_native(environment.url, "GOOD", scopes=["a"])).scopes == ["a"]


async def test_the_descriptor_keeps_unknown_fields(environment: Environment) -> None:
    descriptor = await fetch_descriptor(environment.url)
    assert descriptor["environmentId"] == "env-1"
    assert descriptor["capabilities"]["mcpApprovalCodes"] is True
    assert "machine" not in descriptor["platform"]
    assert descriptor.get("somethingNew") == 1


async def test_an_unreachable_environment_raises() -> None:
    with pytest.raises(T3ConnectionError):
        await fetch_descriptor("http://127.0.0.1:1")


def test_no_repr_has_a_token() -> None:
    secret = "s3cret"
    mcp = T3Credentials(
        base_url="http://t3.test",
        environment_id="env-1",
        access_token=secret,
        expires_at=EXPIRES,
        scopes=[],
        access="auto",
        client_id="c",
    )
    native = T3NativeCredentials(
        base_url="http://t3.test", access_token=secret, expires_at=EXPIRES, scopes=[]
    )
    assert mcp.access_token == native.access_token == secret
    for value in (
        mcp,
        native,
        T3Client.from_credentials(mcp),
        T3NativeClient.from_credentials(native),
    ):
        assert "t3.test" in repr(value)
        assert secret not in repr(value) + str(value)


def test_expiry_is_an_aware_time() -> None:
    def native(expires_at: datetime) -> T3NativeCredentials:
        return T3NativeCredentials(base_url="u", access_token="t", expires_at=expires_at, scopes=[])

    here = timezone(timedelta(hours=2))
    past = datetime(2026, 1, 1, 12, tzinfo=here)
    assert native(past).is_expired
    assert native(past).expires_at == past
    with pytest.raises(TypeError):
        native(datetime(2026, 1, 1))


def test_an_unknown_access_level_is_refused() -> None:
    with pytest.raises(ValueError, match="admin"):
        pair("http://t3.test", "GOOD", access="admin")  # ty: ignore[invalid-argument-type, unused-coroutine]
