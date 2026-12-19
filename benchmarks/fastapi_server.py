"""FastAPI reference server for the Levitate benchmark.

Run from the repository root, for example:
  python -m uvicorn fastapi_server:app --app-dir benchmarks --host 127.0.0.1 --port 39003 --no-access-log --log-level warning

Requires: fastapi, uvicorn[standard] (httptools; uvloop is not available on Windows).
"""
from fastapi import FastAPI
from fastapi.responses import PlainTextResponse

app = FastAPI()


@app.get("/")
async def root() -> PlainTextResponse:
    return PlainTextResponse("hello")


@app.get("/json")
async def json_route():
    return {"message": "hello", "ok": True}


@app.get("/users/{user_id}")
async def user(user_id: str):
    return {"id": user_id}
