"""A small client for the two Manual Hive routes the integration uses.

The token has the ``home-assistant`` scope: it may read ``GET
/api/ha/summary`` and mark reminders done (``POST /api/tasks/{id}/done``);
Manual Hive refuses it everywhere else.
"""

from __future__ import annotations

import asyncio
from collections.abc import Mapping
from dataclasses import dataclass
from typing import Any

import aiohttp
from multidict import CIMultiDict
from yarl import URL

from .const import DONE_PATH, REQUEST_TIMEOUT, SCHEMA_VERSION, SUMMARY_PATH


class ManualHiveError(Exception):
    """The server could not be reached or answered something unexpected."""


class ManualHiveAuthError(ManualHiveError):
    """The token is invalid, expired or revoked (401)."""


class ManualHiveScopeError(ManualHiveError):
    """The token may not do this (403): wrong scope or role."""


@dataclass
class Fetched:
    """A summary and its ETag; ``data`` is ``None`` when it did not change."""

    data: dict[str, Any] | None
    etag: str | None


def normalize_url(url: str) -> str:
    """The base URL without trailing slashes or whitespace."""
    return url.strip().rstrip("/")


def canonical_url(url: str) -> str:
    """The base URL in one spelling: scheme and host in lower case, the port
    always given, no trailing slash (``HTTP://Box:80/`` and ``http://box``
    are the same server). The config flow's unique id when the server sends
    no ``instance_id``."""
    parsed = URL(normalize_url(url))
    scheme = (parsed.scheme or "").lower()
    host = (parsed.host or "").lower()
    port = parsed.port
    path = parsed.path.rstrip("/")
    return f"{scheme}://{host}:{port}{path}"


def schema_of(body: dict[str, Any]) -> int:
    """The summary's ``schema`` number; a missing or malformed one is an
    unexpected answer (:class:`ManualHiveError`), never a crash."""
    raw = body.get("schema", 0)
    if isinstance(raw, bool):
        raise ManualHiveError("this does not look like a Manual Hive server")
    try:
        return int(raw)
    except (TypeError, ValueError) as err:
        raise ManualHiveError("this does not look like a Manual Hive server") from err


def instance_id_of(body: dict[str, Any]) -> str | None:
    """The server's ``instance_id`` (32 hex digits), if it sent a valid one."""
    raw = body.get("instance_id")
    if isinstance(raw, str) and len(raw) == 32 and all(c in "0123456789abcdef" for c in raw):
        return raw
    return None


class ManualHiveClient:
    """Talks to one Manual Hive server."""

    def __init__(self, session: aiohttp.ClientSession, url: str, token: str) -> None:
        self._session = session
        self._url = normalize_url(url)
        self._token = token.strip()

    @property
    def url(self) -> str:
        """The server's base URL."""
        return self._url

    def _headers(self) -> dict[str, str]:
        return {
            "Authorization": f"Bearer {self._token}",
            "Accept": "application/json",
        }

    async def _request(
        self, method: str, path: str, headers: dict[str, str] | None = None
    ) -> tuple[int, Mapping[str, str], Any]:
        all_headers = self._headers() | (headers or {})
        try:
            async with asyncio.timeout(REQUEST_TIMEOUT.total_seconds()):
                async with self._session.request(
                    method,
                    f"{self._url}{path}",
                    headers=all_headers,
                    allow_redirects=False,
                ) as resp:
                    body: Any = None
                    if resp.status not in (204, 304):
                        try:
                            body = await resp.json(content_type=None)
                        except ValueError:
                            body = None
                    return resp.status, CIMultiDict(resp.headers), body
        except (aiohttp.ClientError, TimeoutError) as err:
            raise ManualHiveError(f"cannot reach Manual Hive: {err}") from err

    @staticmethod
    def _check(status: int, body: Any) -> None:
        message = body.get("message") if isinstance(body, dict) else None
        if status == 401:
            raise ManualHiveAuthError(message or "the token was refused")
        if status == 403:
            raise ManualHiveScopeError(message or "the token may not do this")
        if status >= 400:
            raise ManualHiveError(message or f"Manual Hive answered {status}")

    async def summary(self, etag: str | None = None) -> Fetched:
        """``GET /api/ha/summary``; ``data`` is ``None`` on 304."""
        headers = {"If-None-Match": etag} if etag else None
        status, resp_headers, body = await self._request("GET", SUMMARY_PATH, headers)
        new_etag = resp_headers.get("ETag")
        if status == 304:
            return Fetched(data=None, etag=new_etag or etag)
        self._check(status, body)
        if status != 200 or not isinstance(body, dict) or "devices" not in body:
            raise ManualHiveError("this does not look like a Manual Hive server")
        if schema_of(body) > SCHEMA_VERSION:
            # Newer servers only add fields within a schema version.
            raise ManualHiveError(
                "this Manual Hive server is newer than the integration: update it"
            )
        return Fetched(data=body, etag=new_etag)

    async def mark_done(self, task_id: int) -> None:
        """``POST /api/tasks/{id}/done``: the reminder is done today."""
        status, _, body = await self._request("POST", DONE_PATH.format(id=int(task_id)))
        self._check(status, body)
