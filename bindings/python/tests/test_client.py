"""Offline: every endpoint points at a closed local port, caches live in a temp folder."""

import asyncio
import os

import pytest

# Nothing listens on port 9: no test can reach the real site or Hugging Face.
os.environ["PF_API"] = "http://127.0.0.1:9"
os.environ["HF_ENDPOINT"] = "http://127.0.0.1:9"
os.environ["PF_NO_RESCUE"] = "1"

from pirateface_rs import (  # noqa: E402
    CancelToken,
    Client,
    DownloadRequest,
    Options,
    PirateFaceError,
)


@pytest.fixture
def client(tmp_path):
    return Client(Options(hf_token="", hf_cache=str(tmp_path / "hub"), cache_dir=str(tmp_path / "pf"), use_swarm=False))


def test_bad_repo_id_is_invalid(client):
    with pytest.raises(PirateFaceError.Invalid):
        asyncio.run(client.plan(DownloadRequest(repo="../etc")))


def test_cancelled_token_stops_the_call(client):
    token = CancelToken()
    token.cancel()
    with pytest.raises(PirateFaceError.Cancelled):
        asyncio.run(client.download(DownloadRequest(repo="org/model"), cancel=token))


def test_unreachable_endpoints(client):
    with pytest.raises(PirateFaceError.Unreachable):
        asyncio.run(client.get("org/model", "config.json"))


def test_bad_options_are_refused():
    with pytest.raises(PirateFaceError.Invalid):
        Client(Options(no_upload=True, upload_rate=10))
