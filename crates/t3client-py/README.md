# t3client-rs (Python)

Typed async client for [T3 Code](https://github.com/pingdotgg/t3code) environments: the bindings of
the Rust crate [`t3client`](https://github.com/phil65/t3client-rs). Python 3.14+, no Python
dependencies.

```python
import asyncio

from t3client_rs import T3Client, pair
from t3client_rs.tools import THREAD_LAUNCH


async def main() -> None:
    # A code from `t3 auth pairing create` on the machine that runs T3 Code.
    credentials = await pair("http://127.0.0.1:3773", "PAIRING-CODE")
    async with T3Client.from_credentials(credentials) as t3:
        launched = await t3.call(
            THREAD_LAUNCH,
            {"projectId": "...", "title": "Fix tests", "message": "Fix the failing tests"},
        )
        done = await t3.wait_for_thread(launched["threadId"], run_id=launched.get("runId"))
        print(done["status"])


asyncio.run(main())
```

Every tool of the server's `/mcp` is a constant in `t3client_rs.tools`. `T3Client.call` takes its
input as a plain dict and returns its output as one; both are `TypedDict`s, so a type checker knows
the keys and literals, and both are checked at run time as well: a misspelled key or a text beyond
the server's limit raises `ValueError` before anything is sent. Keys are the wire names
(`threadId`), as in the server's own schemas. Keys and literals of a newer server are passed
through; use `T3Client.call_raw` for tools that this version does not know.

Live events and approvals need the native WebSocket RPC and a sign-in of its own:

```python
from t3client_rs import T3NativeClient, sign_in_native, turn_item_of

credentials = await sign_in_native("http://127.0.0.1:3773", "PAIRING-TOKEN")
async with T3NativeClient.from_credentials(credentials) as t3:
    async for item in t3.subscribe_thread(thread_id):
        if item["kind"] != "event":
            continue
        turn_item = turn_item_of(item["event"])
        if (
            turn_item
            and turn_item["type"] == "approval_request"
            and turn_item["status"] == "waiting"
        ):
            await t3.respond_to_request(thread_id, turn_item["requestId"], decision="accept")
```

`CredentialStore` reads and writes the sign-ins that the `t3c` command and
[pyt3client](https://github.com/phil65/pyt3client) save. All errors derive from `T3Error`.
