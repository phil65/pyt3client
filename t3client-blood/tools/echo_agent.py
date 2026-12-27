#!/usr/bin/env python3
"""An agent without a model for `tools/live.py`: answers over ACP v1 with the word it is asked for.

A prompt with APPROVE asks for permission first, one with SLOW takes 20 seconds.
"""
import json
import re
import sys
import time

MODELS = {"currentModelId": "fake-haiku", "availableModels": [{"modelId": "fake-haiku", "name": "Fake Haiku"}]}


def send(**message: object) -> None:
    print(json.dumps({"jsonrpc": "2.0", **message}), flush=True)


def update(session: str, what: str, /, **fields: object) -> None:
    send(method="session/update", params={"sessionId": session, "update": {"sessionUpdate": what, **fields}})


def say(session: str, text: str) -> None:
    update(session, "agent_message_chunk", content={"type": "text", "text": text})


def allowed(session: str) -> bool:
    call = {"toolCallId": "tc1", "title": "rm -rf nothing", "kind": "execute", "status": "pending", "rawInput": {"command": "rm -rf nothing"}}
    update(session, "tool_call", **call)
    options = [{"optionId": "yes", "name": "Allow", "kind": "allow_once"}, {"optionId": "no", "name": "Reject", "kind": "reject_once"}]
    send(id="ask", method="session/request_permission", params={"sessionId": session, "toolCall": call, "options": options})
    for line in sys.stdin:
        answer = json.loads(line)
        if answer.get("id") == "ask":
            break
    yes = answer.get("result", {}).get("outcome", {}).get("optionId") == "yes"
    update(session, "tool_call_update", toolCallId="tc1", status="completed" if yes else "failed")
    return yes


def main() -> None:
    for line in sys.stdin:
        message = json.loads(line)
        request, method, params = message.get("id"), message.get("method", ""), message.get("params") or {}
        if method == "initialize":
            send(id=request, result={"protocolVersion": 1, "agentCapabilities": {"loadSession": True}, "agentInfo": {"name": "echo", "version": "1"}, "authMethods": []})
        elif method in ("session/new", "session/load", "session/resume"):
            send(id=request, result={"sessionId": params.get("sessionId") or f"s{time.time_ns()}", "models": MODELS})
        elif method == "session/prompt":
            session, text = params["sessionId"], " ".join(b.get("text", "") for b in params.get("prompt", []))
            if "APPROVE" in text:
                say(session, "ALLOWED" if allowed(session) else "DENIED")
            else:
                for i in range(20 if "SLOW" in text else 0):
                    say(session, f"{i} ")
                    time.sleep(1)
                words = re.findall(r"the word (\w+)", text)
                say(session, words[-1] if words else "OK")
            send(id=request, result={"stopReason": "end_turn"})
        elif request is not None and method.startswith("session/"):
            send(id=request, result={})
        elif request is not None and method:
            send(id=request, error={"code": -32601, "message": f"no {method}"})


if __name__ == "__main__":
    main()
