"""Typed async client for T3 Code environments, over MCP and native WebSocket RPC.

```python
from t3client_rs import T3Client, pair
from t3client_rs.tools import THREAD_LIST

credentials = await pair("http://127.0.0.1:3773", "PAIRING-CODE")
async with T3Client.from_credentials(credentials) as t3:
    page = await t3.call(THREAD_LIST, {"allProjects": True})
    for thread in page["threads"]:
        print(thread["threadId"], thread["title"])
```

`t3client_rs.tools` has the MCP tools with their inputs and outputs, `t3client_rs.models` the
types of everything else.
"""

from t3client_rs._t3client_rs import (
    CredentialStore,
    StoreError,
    Subscription,
    T3AuthError,
    T3Client,
    T3ConnectionError,
    T3Credentials,
    T3Error,
    T3HttpError,
    T3McpError,
    T3NativeClient,
    T3NativeCredentials,
    T3ProtocolError,
    T3RpcError,
    T3ToolError,
    __version__,
    default_alias,
    fetch_descriptor,
    pair,
    revoke,
    run_of,
    runtime_request_of,
    select_sign_in,
    sign_in_native,
    turn_item_of,
)
from t3client_rs._tool import ToolSpec


__all__ = [
    "CredentialStore",
    "StoreError",
    "Subscription",
    "T3AuthError",
    "T3Client",
    "T3ConnectionError",
    "T3Credentials",
    "T3Error",
    "T3HttpError",
    "T3McpError",
    "T3NativeClient",
    "T3NativeCredentials",
    "T3ProtocolError",
    "T3RpcError",
    "T3ToolError",
    "ToolSpec",
    "__version__",
    "default_alias",
    "fetch_descriptor",
    "pair",
    "revoke",
    "run_of",
    "runtime_request_of",
    "select_sign_in",
    "sign_in_native",
    "turn_item_of",
]
