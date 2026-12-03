"""Call the services that validators and subnet owners publish on a subnet.

A published service is a url, on chain, to its document (see the services
guide). The document names OpenAPI 3 specs, in JSON or YAML, as ``openapi``
services whose ``endpoint`` is the spec or ``http`` services with the spec at
``spec``, and each spec's servers are where its API is. An operation a spec
secures with the ``btauth/1`` scheme (``apiKey`` headers, ``X-Bittensor-Signature``
among them) is signed by the caller's hotkey, optionally when it also allows
``{}``, and one with no security requirement is open to anyone; when a spec
declares no such scheme, one marked open (``security: []``) is open, one only
other credentials meet is left out, or open with ``{}`` beside them, and any
other is signed, optionally when it allows ``{}``. Each operation is called by
its ``operationId`` (``"GET /path"`` when it has none, or shares it, and left
out when that is taken too) or that name as a command line writes it
(``rent-by-spec``), with one flat set of named inputs: its path and header
parameters in the simple style, its query parameters in the form style, and the
fields of its body, JSON, a form or multipart, so the same names serve code,
forms, command lines and agent tools. A parameter in any other style, a cookie
and a ``content`` parameter are not sent, and an operation that requires one, or
needs a field ``encoding``, or a ``?`` or ``#`` in its path, is left out. A call
is checked against the operation before it is sent: the names of its inputs, the
required ones, and their types and choices.

The document, the spec and the responses come from the service and are not
trusted: the document must list its on-chain hotkey in ``publishers``, every
url must be https to a public host (http and private hosts only when the chain
itself is on this machine, as on a localnet), every request has a deadline, a
signed request is never redirected, and it names the service's hotkey as its
receiver, so a service with another hotkey cannot replay it.

    published = await bittensor.services.discover(client)
    service = await bittensor.services.load(client, netuid=51)
    response = await service.call("listModels")
    signer = await bittensor.http_auth.prepare_signer(wallet, client=client)
    response = await service.call("rentBySpec", {"gpu_type": "RTX 5060"}, signer=signer)
    tools = service.tools()  # each operation as a tool definition, for an agent

A :class:`ServiceError` says what kind it is in ``code``, a
:class:`bittensor.ErrorCode` value where one fits: ``invalid_argument`` (the call
does not fit the operation), ``not_found`` (no such service), ``ambiguous`` (name
one by its hotkey), ``unusable`` (the document or spec cannot be used as
published), ``unreachable``, ``timeout``, ``limit_exceeded``, ``output`` (the
file ``into`` gave cannot be written) and ``http`` (with ``status``).
"""

from __future__ import annotations

import asyncio
import base64
import binascii
import codecs
import contextlib
import dataclasses
import difflib
import functools
import hashlib
import http.client
import ipaddress
import itertools
import json
import math
import mimetypes
import os
import re
import secrets
import socket
import ssl
import threading
import time
import unicodedata
import urllib.error
import urllib.parse
import urllib.request
from dataclasses import dataclass, field
from datetime import datetime, timezone
from typing import IO, Any, Callable, Iterable, Mapping, Optional, TypeVar

from . import http_auth
from ._generated import storage
from .result import BittensorError
from .wallets import is_bittensor_address

__all__ = [
    "Input",
    "Operation",
    "Published",
    "Response",
    "Service",
    "ServiceDocument",
    "ServiceError",
    "Skipped",
    "discover",
    "load",
    "load_document",
    "load_url",
]

MAX_DOCUMENT_BYTES = 8 << 20
# The bytes of a service's specs in all, which bound the memory reading them takes.
MAX_SPEC_BYTES = 16 << 20
# YAML takes many times the time and memory of JSON to read.
MAX_YAML_BYTES = 4 << 20
# The YAML events and values, after aliases are expanded, of a service's specs in all:
# a million take the memory the largest JSON spec does.
MAX_YAML_NODES = 1_000_000
MAX_YAML_DEPTH = 128
MAX_NAME_LENGTH = 200
MAX_SPECS = 8
# A response held in memory; one written to a file as it arrives has no limit.
MAX_RESPONSE_BYTES = 64 << 20
# Seconds a request may take in all, however slowly the host answers: a call, or the
# fetch of all of a service's specs, which can be megabytes, and the fetch of a
# document or a balance.
TIMEOUT = 60.0
FETCH_TIMEOUT = 20.0
# The nodes one spec may take to read: what its operations hold and all they reach by
# reference, each time it is reached, which bounds the time and memory reading it
# takes. Also the nodes one operation's inputs take to check.
RESOLVE_BUDGET = 200_000
RESOLVE_DEPTH = 32
# What an operation costs its spec beyond what it holds: one with nothing in it takes
# the time of five parameters to read, and its path, texts and server count as three.
_OPERATION_NODES = 2
# The nodes of the tool schemas of one call, each definition counted for every tool
# that holds it.
MAX_TOOL_NODES = 2_000_000

_METHODS = ("get", "put", "post", "delete", "patch", "head", "options", "trace")
_JSON = "application/json"
_NOT_GIVEN = object()
# Where a schema's type and choices are, beside the schema itself.
_SHAPE_KEYWORDS = frozenset(["items", "allOf", "anyOf", "oneOf"])
# JSON Schema keywords whose values contain schemas, rather than literal instance data.
_SCHEMA_COLLECTIONS = frozenset(
    [
        "properties",
        "patternProperties",
        "$defs",
        "definitions",
        "dependentSchemas",
        "dependencies",
        "allOf",
        "oneOf",
        "anyOf",
        "prefixItems",
    ]
)
_SCHEMA_KEYWORDS = frozenset(
    [
        "items",
        "additionalProperties",
        "unevaluatedProperties",
        "additionalItems",
        "unevaluatedItems",
        "contains",
        "propertyNames",
        "if",
        "then",
        "else",
        "not",
        "contentSchema",
    ]
)
# Keywords a standalone tool schema cannot use: identifiers and dynamic references
# that resolve against the spec, and the spec's dialect.
_UNPORTABLE_KEYWORDS = frozenset(
    [
        "$schema",
        "$id",
        "$anchor",
        "$dynamicAnchor",
        "$dynamicRef",
        "$recursiveAnchor",
        "$recursiveRef",
    ]
)
_BTAUTH_HEADERS = frozenset(
    h.lower()
    for h in (
        http_auth.HEADER_SIGNATURE,
        http_auth.HEADER_VERSION,
        http_auth.HEADER_HOTKEY,
        http_auth.HEADER_RECEIVER,
        http_auth.HEADER_NONCE,
        http_auth.HEADER_CRYPTO,
    )
)
# Headers the client writes itself, and those OpenAPI says a parameter cannot name.
_RESERVED_HEADERS = {
    "accept",
    "authorization",
    "connection",
    "content-length",
    "content-type",
    "host",
    "transfer-encoding",
}
# Security schemes a signature cannot stand in for, but for btauth/1 headers as API keys.
_FOREIGN_SCHEMES = frozenset(["apiKey", "http", "oauth2", "openIdConnect", "mutualTLS"])
_TOKEN = re.compile(r"[!#$%&'*+.^_`|~0-9A-Za-z-]+")
_USER_AGENT = "bittensor-services/1"
# An error's text is read from its start only, as some charsets are slow to decode.
_MESSAGE_BYTES = 8 << 10


class ServiceError(BittensorError):
    """A service cannot be used as published, or a call does not fit its operation."""

    def __init__(self, message: str, *, status: Optional[int] = None, code: str = "unusable"):
        # The message quotes what the service sent, which a terminal must not act
        # on, and one line of it must not pass for another.
        super().__init__(_line(message))
        self.status = status  # the HTTP status, when the service answered
        self.code = code  # its kind, as the module lists them


class _Spec(dict):
    """An OpenAPI spec, with the target of each reference followed in it. A reference
    can be as long as the spec and be reached from many places, so each is read once."""

    def __init__(self, *args):
        super().__init__(*args)
        # By the string itself, kept here so that no other takes its place: telling
        # one text from an equal one means reading both.
        self.targets: dict[int, tuple[str, Any]] = {}
        self.budget = [RESOLVE_BUDGET]


@dataclass(frozen=True)
class Input:
    """A named input of an operation."""

    name: str
    # path, query or header: a parameter; field: a field of the body object;
    # body: the whole body, when it is not an object of named fields
    location: str
    required: bool
    description: str
    schema: Mapping[str, Any] = field(repr=False)
    # How a parameter writes a list or an object, by its OpenAPI explode
    explode: bool = field(default=False, repr=False)
    required_in_body: bool = field(default=False, repr=False)
    # A file: bytes, a (filename, bytes) pair, a binary file, or base64 text
    binary: bool = field(default=False, repr=False)

    @property
    def must_supply(self) -> bool:
        """Whether a caller must provide this value explicitly."""
        return self.required and (
            self.location == "body" or not any(k in self.schema for k in ("const", "default"))
        )

    @property
    def command(self) -> str:
        """The name as a command line writes it: ``gpu_type`` is ``gpu-type``."""
        return _kebab(self.name)


@dataclass(frozen=True)
class Operation:
    """An operation a service offers, called with :meth:`Service.call`."""

    id: str  # its operationId, or "GET /path" when it has none or shares it
    method: str
    path: str
    # hotkey: signed by the caller's hotkey; optional: signed when a signer is
    # given, as for a paid tier over a free one; open: never signed
    auth: str
    summary: str
    description: str
    inputs: tuple[Input, ...] = field(repr=False)
    api_url: str = field(repr=False)  # its server: its own, its path's, or the spec's
    body_type: str = field(default="", repr=False)  # the Content-Type of its body
    tags: tuple[str, ...] = ()
    body_input: Optional[Input] = field(default=None, repr=False)
    # json, form (urlencoded), multipart, or raw: bytes or text as they are
    body_kind: str = field(default="json", repr=False)
    spec: _Spec = field(default_factory=_Spec, repr=False, compare=False)

    def prepare(self, inputs: Optional[Mapping[str, Any]] = None, *, body: Any = _NOT_GIVEN):
        """Construct the unsigned request without network or wallet access.

        Pass body to supply the exact body, including JSON null, instead of its fields.
        """
        try:
            return _request(self, {} if inputs is None else inputs, body)
        except UnicodeEncodeError as error:  # text that is not Unicode, as a lone surrogate
            raise ServiceError(
                f"{self.id} cannot send its inputs: {error}", code="invalid_argument"
            ) from None

    @property
    def command(self) -> str:
        """The name as a command line writes it: ``rentBySpec`` is ``rent-by-spec``."""
        return _kebab(self.id)

    @functools.cached_property
    def _schemas(self) -> dict[str, Any]:
        """Each input's schema by its name, the references its type and choices are
        read through replaced by their targets under one work budget."""
        budget = [RESOLVE_BUDGET]
        return {item.name: _resolve(self.spec, item.schema, budget) for item in self.inputs}

    @functools.cached_property
    def _body_schema(self) -> Any:
        if self.body_input is None:
            return {}
        if self.body_input.name in self._schemas:
            return self._schemas[self.body_input.name]
        return _resolve(self.spec, self.body_input.schema, [RESOLVE_BUDGET])

    @property
    def tool_name(self) -> str:
        """Its command name within the 64 characters agent tools allow."""
        command = self.command
        if len(command) <= 64:
            return command
        return command[:55].rstrip("-") + "-" + hashlib.sha256(command.encode()).hexdigest()[:8]


@dataclass(frozen=True)
class Skipped:
    """An operation of the spec that is not offered, and why."""

    method: str  # "" when it is the whole path, or the spec at that url
    path: str
    id: str  # its operationId, "" when it has none
    reason: str

    def __str__(self) -> str:
        name = f"{self.method} {self.path}".strip()
        return f"{name} ({self.id}) {self.reason}" if self.id else f"{name} {self.reason}"


@dataclass(frozen=True)
class Response:
    """What a service answered, whatever its status."""

    status: int
    headers: Mapping[str, str]  # by lowercase name
    content: bytes = field(repr=False)
    url: str = ""  # effective URL after redirects

    @property
    def ok(self) -> bool:
        return 200 <= self.status < 300

    @property
    def content_type(self) -> str:
        return _base_type(self.headers.get("content-type", ""))

    @property
    def is_json(self) -> bool:
        return _is_json(self.content_type)

    @property
    def text(self) -> str:
        return self._decoded(self.content)

    @property
    def message(self) -> str:
        """What an error response says: its message when it is JSON with one, else the
        start of its text."""
        try:
            parsed = self.json() if self.is_json else None
        except (ValueError, RecursionError):
            parsed = None
        if isinstance(parsed, dict):
            error = parsed.get("error")
            for message in (
                error.get("message") if isinstance(error, dict) else None,
                parsed.get("message"),
                parsed.get("detail"),
                error,
            ):
                if isinstance(message, str) and message.strip():
                    return message.strip()
        return self._decoded(self.content[:_MESSAGE_BYTES]).strip()

    def _decoded(self, content: bytes) -> str:
        # JSON is UTF-8 whatever charset it names, and some charsets are slow to decode.
        charset = (
            None
            if self.is_json
            else re.search(r"charset=\"?([\w.:-]+)", self.headers.get("content-type", ""))
        )
        name = charset.group(1) if charset else "utf-8"
        try:
            # Python decodes these as text, but they are not charsets, and punycode is slow.
            if codecs.lookup(name).name in ("punycode", "idna"):
                raise LookupError(name)
            return content.decode(name, "replace")
        except (LookupError, UnicodeError):  # a charset that is not one, or not text
            return content.decode("utf-8", "replace")

    def json(self) -> Any:
        """The body as JSON; NaN and Infinity are not JSON, nor is a number past them."""
        return json.loads(self.content, parse_constant=_not_json, parse_float=_finite)

    def raise_for_status(self) -> Response:
        """The response, or a ServiceError with its ``status`` when it is not a 2xx."""
        if self.ok:
            return self
        message = self.message[:200]
        raise ServiceError(
            f"HTTP {self.status}" + (f": {message}" if message else ""),
            status=self.status,
            code="http",
        )


@dataclass(frozen=True, kw_only=True)
class ServiceDocument:
    """A publisher's payment and identity metadata, independent of its API spec."""

    netuid: int
    hotkey: str
    url: str
    name: str
    description: str = field(repr=False)
    balance_url: str = field(repr=False)
    document_url: str = field(repr=False)
    document: Mapping[str, Any] = field(repr=False)
    local: bool = field(default=False, repr=False)
    owner: Optional[bool] = field(default=None, repr=False)
    _keys_endpoint: Any = field(default=None, repr=False, compare=False)

    @property
    def signable(self) -> bool:
        """Whether requests to it may be signed. The chain ties a published service's
        hotkey to its url. A document read by its url can name any hotkey, and a
        request signed for that hotkey could be passed on to its real service, so
        URL mode signs only when both the document and request stay on this machine."""
        return self.owner is not None or (self.local and _is_local(self.document_url))

    def _check_signable(self, url: str) -> None:
        if self.owner is None and not (self.signable and _is_local(url)):
            raise ServiceError(
                f"{self.url} was read by its url, so nothing ties hotkey {self.hotkey} to it; "
                "signed requests require a published service or a local document and endpoint",
                code="invalid_argument",
            )

    @property
    def keys(self) -> _ServiceKeys:
        """Manage the signing hotkey's API keys, if the service advertises them."""
        return _ServiceKeys(self)

    async def balance(self, hotkey_ss58: Optional[str] = None, *, signer: Any = None) -> dict:
        """The hotkey's balance at the service, as its ``balance`` url answers it.

        The url is read unsigned, then signed by ``signer`` (whose hotkey is the
        default) when the service answers that it needs a signature.
        """
        if signer is not None:
            signer = http_auth.resolve_signer(signer, role="hotkey")
            hotkey_ss58 = hotkey_ss58 or signer.ss58_address
        if not hotkey_ss58:
            raise ServiceError("name the hotkey whose balance to read", code="invalid_argument")
        if not is_bittensor_address(hotkey_ss58):
            raise ServiceError(
                "the balance needs a valid Bittensor hotkey address", code="invalid_argument"
            )
        split = urllib.parse.urlsplit(self.balance_url)
        params = urllib.parse.parse_qsl(split.query, keep_blank_values=True)
        query = urllib.parse.urlencode(
            [(k, v) for k, v in params if k != "hotkey"] + [("hotkey", hotkey_ss58)]
        )
        url = urllib.parse.urlunsplit(split._replace(query=query))
        target = urllib.parse.urlunsplit(("", "", split.path or "/", query, ""))

        def read(key=None) -> Response:
            headers = {"User-Agent": _USER_AGENT, "Accept": _JSON}
            if key is not None:
                headers.update(
                    http_auth.sign(key, method="GET", path=target, receiver_ss58=self.hotkey)
                )
            return _send("GET", url, headers, b"", self.local, MAX_DOCUMENT_BYTES, FETCH_TIMEOUT)

        response = await _threaded(read)
        if response.status in (401, 403) and signer is not None:
            if signer.ss58_address != hotkey_ss58:
                raise ServiceError(
                    "the balance must be signed by the requested hotkey", code="invalid_argument"
                )
            self._check_signable(url)
            response = await _threaded(read, signer)
        record = _json_object(response, url, "the balance")
        if "hotkey" in record and record["hotkey"] != hotkey_ss58:
            raise ServiceError(f"the balance at {url} is {record['hotkey']}'s, not {hotkey_ss58}'s")
        return record


@dataclass(frozen=True)
class _ServiceKeys:
    """API keys issued by a service against one hotkey's gamma balance."""

    _service: ServiceDocument = field(repr=False)

    @functools.cached_property
    def _url(self) -> str:
        service = self._service
        endpoint = service._keys_endpoint
        if endpoint is None:
            raise ServiceError(f"{service.name} does not offer API keys", code="not_found")
        if not isinstance(endpoint, str) or not endpoint or re.search(r"[^!-~]|[?#\\]", endpoint):
            raise ServiceError("the keys url must be a collection url without a query or fragment")
        try:
            url = _checked_url(
                urllib.parse.urljoin(service.document_url, endpoint), "the keys", service.local
            )
        except (ServiceError, ValueError):
            raise ServiceError("the keys url must be a plain HTTPS url to a public host") from None
        if urllib.parse.urlsplit(url).scheme != "https" and not _is_local(url):
            raise ServiceError("the keys url must use HTTPS outside loopback")
        service._check_signable(url)
        return url

    async def create(
        self, *, signer: Any, name: Optional[str] = None, expires_at: Optional[str] = None
    ) -> dict:
        """Issue a key. The response is the only time its secret is returned."""
        if name is not None and not isinstance(name, str):
            raise ServiceError("the key name must be text", code="invalid_argument")
        if expires_at is not None:
            expiry = _key_time(expires_at)
            if expiry is None or expiry <= datetime.now(timezone.utc):
                raise ServiceError(
                    "key expiry must be a future UTC timestamp", code="invalid_argument"
                )
        fields = {k: v for k, v in (("name", name), ("expires_at", expires_at)) if v is not None}
        url = self._url
        try:
            record = await self._request("POST", url, 201, signer, fields)
        except ServiceError as error:
            if error.code == "invalid_argument" or (
                error.status is not None and 400 <= error.status < 500
            ):
                raise
            raise ServiceError(
                f"{error}. List your API keys before retrying creation",
                status=error.status,
                code=error.code,
            ) from None
        if (
            not _key_record(record)
            or not isinstance(record.get("api_key"), str)
            or not re.fullmatch(r"[A-Za-z0-9._~+/-]+=*", record["api_key"])
        ):
            raise ServiceError(
                "the service returned an invalid API key record. List your API keys before retrying"
            )
        return {name: record[name] for name in ("key_id", "api_key", "name", "expires_at")}

    async def list(self, *, signer: Any) -> dict:
        """List the signing hotkey's keys, without their secrets."""
        record = await self._request("GET", self._url, 200, signer)
        keys = record.get("keys")
        if not isinstance(keys, list):
            raise ServiceError("the service returned an invalid API key list")
        listed = {}
        for key in keys:
            if (
                not _key_record(key)
                or _key_time(key.get("created_at")) is None
                or key["key_id"] in listed
            ):
                raise ServiceError("the service returned an invalid API key list")
            listed[key["key_id"]] = {
                name: key[name] for name in ("key_id", "name", "created_at", "expires_at")
            }
        return {"keys": list(listed.values())}

    async def revoke(self, key_id: str, *, signer: Any) -> None:
        """Revoke a key that belongs to the signing hotkey."""
        if not _key_id(key_id):
            raise ServiceError("invalid API key id", code="invalid_argument")
        await self._request("DELETE", f"{self._url.removesuffix('/')}/{key_id}", 204, signer)

    async def _request(
        self, method: str, url: str, status: int, signer: Any, body: Optional[dict] = None
    ) -> dict:
        if signer is None:
            raise ServiceError(
                "API key management requires a hotkey signer", code="invalid_argument"
            )
        service = self._service
        split = urllib.parse.urlsplit(url)
        try:
            data = _json_text(body).encode() if body else b""
        except UnicodeEncodeError:
            raise ServiceError(
                "API key metadata must be UTF-8 text", code="invalid_argument"
            ) from None

        def send() -> Response:
            headers = {
                "User-Agent": _USER_AGENT,
                "Accept": _JSON,
                "Cache-Control": "no-cache, no-store",
            }
            if data:
                headers["Content-Type"] = _JSON
            headers.update(
                http_auth.sign(
                    signer,
                    method=method,
                    path=split.path or "/",
                    body=data,
                    receiver_ss58=service.hotkey,
                )
            )
            return _send(
                method, url, headers, data, service.local, MAX_DOCUMENT_BYTES, FETCH_TIMEOUT
            )

        try:
            response = await _threaded(send)
        except ServiceError as error:
            # A malformed HTTP reply can carry its raw status line in a transport exception.
            raise ServiceError(
                f"API keys endpoint request failed ({error.code})",
                status=error.status,
                code=error.code,
            ) from None
        if response.status != status:
            # An error may echo credentials. Only successful creation returns a secret.
            reason = {
                402: "insufficient_balance",
                404: "not_found",
                409: "too_many_keys",
            }.get(response.status)
            message = f"HTTP {response.status}" + (f": {reason}" if reason else "")
            if response.ok:
                message = f"unexpected {message} (expected {status})"
            raise ServiceError(message, status=response.status, code="http")
        return {} if status == 204 else _json_object(response, url, "the API keys endpoint")


def _key_id(value: Any) -> bool:
    return (
        isinstance(value, str)
        and value not in (".", "..")
        and re.fullmatch(r"[A-Za-z0-9._~-]+", value) is not None
    )


def _key_record(record: Any) -> bool:
    return (
        isinstance(record, dict)
        and _key_id(record.get("key_id"))
        and "name" in record
        and (record["name"] is None or isinstance(record["name"], str))
        and "expires_at" in record
        and (record["expires_at"] is None or _key_time(record["expires_at"]) is not None)
    )


def _key_time(value: Any) -> Optional[datetime]:
    """Parse the wire's UTC timestamps with the same precision on every supported Python."""
    if not isinstance(value, str):
        return None
    match = re.fullmatch(
        r"([0-9]{4}-[0-9]{2}-[0-9]{2}[Tt][0-9]{2}:[0-9]{2}:[0-9]{2})"
        r"(?:\.([0-9]{1,6}))?(?:[Zz]|\+00:00)",
        value,
    )
    if match is not None:
        fraction = (match[2] or "").ljust(6, "0")
        try:
            return datetime.fromisoformat(f"{match[1]}.{fraction}+00:00")
        except ValueError:
            pass
    return None


@dataclass(frozen=True)
class Service(ServiceDocument):
    """A published service with the operations its API specs offer or skip."""

    operations: Mapping[str, Operation] = field(repr=False)
    tags: Mapping[str, str] = field(default_factory=dict, repr=False)
    skipped: tuple[Skipped, ...] = field(default=(), repr=False)
    spec_urls: tuple[str, ...] = field(default=(), repr=False)  # every spec it offers from
    _gateways: Optional[Mapping[str, set[str]]] = field(default=None, repr=False, compare=False)

    def _gateway_url(self, target: str) -> str:
        """The base URL for a tool using an API key from this service."""
        if self._gateways is None:
            raise ServiceError("could not read all of the service's OpenAPI operations")
        urls = self._gateways.get(target, set())
        if len(urls) == 1:
            return next(iter(urls))
        detail = "more than one" if urls else "no"
        raise ServiceError(
            f"{self.name} has {detail} bearer base URL for {target}", code="invalid_argument"
        )

    def operation(self, name: str) -> Operation:
        """An operation by its id, its command name (``rent-by-spec``) or its tool name."""
        # Only a name that is the operation's own: one written another way can be the
        # name the spec gave another operation.
        op = self.operations.get(name) or next(
            (op for op in self.operations.values() if name in (op.command, op.tool_name)), None
        )
        if op is None:
            wanted = _kebab(name)
            for skip in self.skipped:
                if wanted and wanted in (_kebab(f"{skip.method} {skip.path}"), _kebab(skip.id)):
                    raise ServiceError(
                        f"{name!r} is not offered by {self.name}: {skip}", code="invalid_argument"
                    )
            hint = _did_you_mean(wanted, [op.command for op in self.operations.values()])
            raise ServiceError(
                f"no operation {name!r} at {self.name}{hint}", code="invalid_argument"
            )
        return op

    def tool(self, operation: str) -> dict:
        """An operation as a tool definition, as agent frameworks take one: its
        ``name`` (which :meth:`call` takes back), its ``description`` and
        ``input_schema``, the JSON Schema of its inputs. A file input is base64 text."""
        return self._tools((self.operation(operation),))[0]

    def tools(self) -> list[dict]:
        """Every operation's standalone tool definition."""
        return self._tools(self.operations.values())

    def _tools(self, operations: Iterable[Operation]) -> list[dict]:
        # Each schema a reference reaches is copied once for the tools of one call, and
        # kept with the references it holds and what it cost to copy.
        definitions: dict[tuple[int, str], tuple[Any, set[str], int]] = {}
        budget = [MAX_TOOL_NODES]
        try:
            return [self._tool(op, definitions, budget) for op in operations]
        except _Spent:
            raise ServiceError(
                "the tool schemas are too large; request one operation's schema",
                code="limit_exceeded",
            ) from None

    def _tool(
        self,
        op: Operation,
        definitions: dict[tuple[int, str], tuple[Any, set[str], int]],
        budget: list[int],
    ) -> dict:
        # Every tool takes the definitions it reaches as its $defs, so recursive schemas
        # stay finite and each tool stands alone, and is charged for each of them. A
        # copy keeps the spec's literals as they are and only drops what a tool cannot
        # use. It describes a request: a read-only property is the service's to fill,
        # and OpenAPI 3.0's ``nullable`` is JSON Schema's null type.
        spec = op.spec

        def copy(node: Any, refs: set[str], mode="schema", depth=0) -> Any:
            _charge(budget, _node_cost(node))
            if depth > 128:
                raise ServiceError(
                    f"{op.id} has a schema nested too deep for a tool", code="limit_exceeded"
                )
            if mode == "text":
                return _plain(node)
            child = "schema" if mode == "schemas" else "literal"
            if isinstance(node, list):
                return [copy(v, refs, child, depth + 1) for v in node]
            if not isinstance(node, dict):
                return node
            out = {}
            for key, value in node.items():
                _charge(budget, _node_cost(key))
                child = "schema" if mode == "schemas" else "literal"
                if mode == "schema":
                    if key == "$ref":
                        if isinstance(value, str) and value.startswith("#/"):
                            _charge(budget, _node_cost(value))
                            refs.add(value)
                            out[key] = "#/$defs/" + _definition_name(value)
                        continue  # a reference outside the spec says nothing here
                    if key in _UNPORTABLE_KEYWORDS:
                        continue
                    if key == "format" and value == "binary":
                        out["contentEncoding"] = "base64"
                        continue
                    if key in ("description", "title") and isinstance(value, str):
                        child = "text"
                    elif key in _SCHEMA_COLLECTIONS:
                        child = "schemas"
                    elif key in _SCHEMA_KEYWORDS:
                        child = "schemas" if isinstance(value, list) else "schema"
                out[key] = copy(value, refs, child, depth + 1)
            if mode == "schema":
                if "contentMediaType" in node and "contentEncoding" not in node:
                    out["contentEncoding"] = "base64"
                properties = node.get("properties")
                hidden = {
                    name
                    for name, prop in (properties.items() if isinstance(properties, dict) else ())
                    if _get(prop, "readOnly") is True
                    or _get(_deref(spec, prop, budget), "readOnly") is True
                }
                if hidden and isinstance(out.get("properties"), dict):
                    out["properties"] = {
                        k: v for k, v in out["properties"].items() if k not in hidden
                    }
                    if isinstance(out.get("required"), list):
                        out["required"] = [
                            r for r in out["required"] if not (isinstance(r, str) and r in hidden)
                        ]
                if node.get("nullable") is True:
                    out.pop("nullable", None)
                    if isinstance(out.get("enum"), list) and None not in out["enum"]:
                        out["enum"] = [*out["enum"], None]
                    if isinstance(out.get("type"), str):
                        out["type"] = [out["type"], "null"]
                    elif "type" not in out:
                        out = {"anyOf": [out, {"type": "null"}]}
            return out

        refs: set[str] = set()
        properties = {}
        for item in op.inputs:
            _charge(budget, _node_cost(item.name) + _node_cost(item.description))
            schema = copy(item.schema, refs)
            if isinstance(schema, dict) and item.description:
                schema.setdefault("description", _plain(item.description))
            properties[item.name] = schema
        input_schema = {
            "type": "object",
            "additionalProperties": copy(_more_fields(op), refs),
            "properties": properties,
            "required": [item.name for item in op.inputs if item.must_supply],
        }
        reached: dict[str, Any] = {}
        pending = sorted(refs)
        while pending:
            ref = pending.pop()
            if ref in reached:
                continue
            key = (id(spec), ref)
            if key in definitions:
                _charge(budget, definitions[key][2])
            else:
                left = budget[0]
                _charge(budget, _node_cost(ref))
                target = _pointer(spec, ref)
                found: set[str] = set()
                copied = copy({} if target is None else target, found)
                definitions[key] = (copied, found, left - budget[0])
            reached[ref], more, _ = definitions[key]
            pending.extend(more - reached.keys())
        if reached:
            input_schema["$defs"] = {_definition_name(ref): reached[ref] for ref in sorted(reached)}
        description = "\n\n".join(
            t for t in (op.summary, op.description if op.description != op.summary else "") if t
        )
        _charge(budget, _node_cost(description))
        return {
            "name": op.tool_name,
            "description": _plain(description),
            "input_schema": input_schema,
        }

    async def call(
        self,
        operation: str,
        inputs: Optional[Mapping[str, Any]] = None,
        *,
        signer: Any = None,
        body: Any = _NOT_GIVEN,
        timeout: float = TIMEOUT,
        into: Optional[Callable[[Response], Optional[IO[bytes]]]] = None,
    ) -> Response:
        """Call an operation with its inputs by name; returns the response whatever its status.

        A list repeats a query parameter, or joins it with commas when its spec sets
        ``explode: false``, and a file input takes bytes, a
        ``(filename, bytes)`` pair, a binary file or base64 text. A ``hotkey``
        operation needs ``signer``, and an ``optional`` one is signed when it is
        given: anything :func:`bittensor.http_auth.sign` accepts, prepared with
        :func:`bittensor.http_auth.prepare_signer`.

        ``into`` streams a successful body: called with the response before its
        body, it returns a binary file to write the body to as it arrives, or None
        to read it into ``content``. A streamed body has no size limit and no
        deadline of its own, each wait for more taking at most ``timeout``, so a
        long answer, as a stream of events, is not cut off; its ``content`` is empty.
        """
        op = self.operation(operation)
        method, url, target, headers, data = op.prepare(inputs, body=body)
        if op.auth == "hotkey" and signer is None:
            raise ServiceError(
                f"{op.id} is signed by a hotkey; pass a signer", code="invalid_argument"
            )
        if signer is not None and op.auth != "open":
            self._check_signable(url)

        def send() -> Response:
            # Signed as it is sent: a signature made before a wait for a thread goes stale.
            if signer is not None and op.auth != "open":
                headers.update(
                    http_auth.sign(
                        signer, method=method, path=target, body=data, receiver_ss58=self.hotkey
                    )
                )
            return _send(method, url, headers, data, self.local, MAX_RESPONSE_BYTES, timeout, into)

        return await _threaded(send)


async def load(client, netuid: int, hotkey_ss58: Optional[str] = None) -> Service:
    """Read the service a hotkey published on a subnet, with its document and spec.

    Without ``hotkey_ss58`` it is the subnet owner's service.
    A validator can publish a service too, under any name, so another is used only when
    named by its hotkey.
    """
    return await _load_published(client, netuid, hotkey_ss58, _fetch_service)


async def load_document(client, netuid: int, hotkey_ss58: Optional[str] = None) -> ServiceDocument:
    """Read current publisher and payment metadata without fetching its OpenAPI spec."""
    return await _load_published(client, netuid, hotkey_ss58, _document)


_Document = TypeVar("_Document", bound=ServiceDocument)


async def _load_published(
    client,
    netuid: int,
    hotkey_ss58: Optional[str],
    fetch: Callable[[int, str, str, bool], _Document],
) -> _Document:
    snapshot, local = await asyncio.gather(client.at(), _on_local_chain(client))
    published = await snapshot.read("services", netuid=netuid)
    if hotkey_ss58 is None:
        if not published:
            raise ServiceError(f"netuid {netuid} has no services", code="not_found")
        hotkey_ss58 = next((hotkey for hotkey, entry in published.items() if entry["owner"]), None)
        if hotkey_ss58 is None:
            raise ServiceError(
                f"netuid {netuid} has no service from its subnet owner; name a validator's "
                "hotkey: " + ", ".join(sorted(published)),
                code="ambiguous",
            )
    entry = published.get(hotkey_ss58)
    if entry is None:
        raise ServiceError(
            f"{hotkey_ss58} has published no service on netuid {netuid}", code="not_found"
        )
    service = await _threaded(fetch, netuid, hotkey_ss58, entry["url"], local)
    return dataclasses.replace(service, owner=entry["owner"])


async def load_url(
    url: str, netuid: Optional[int] = None, hotkey_ss58: Optional[str] = None
) -> Service:
    """Read the service a document describes, by its url, without the chain: to
    check a document before it is published, or to use one known by its url.

    The document is held to the rules of a published one: a url on this machine
    may use http and private hosts, as on a localnet, any other only https to
    public hosts. It must list ``netuid`` and ``hotkey_ss58`` in ``publishers``,
    and without them it must list exactly one publisher, whose service it is.
    Signed requests require both the document and endpoint to be on this machine.
    """
    local = _is_local(url)
    try:
        _checked_url(url, "the services document", local)
    except ServiceError as error:  # the caller's url, not the publisher's
        raise ServiceError(str(error), code="invalid_argument") from None
    try:
        return await _threaded(_fetch_service, netuid, hotkey_ss58, url, local)
    except _Unlisted as error:  # the caller's netuid or hotkey, not the document's
        raise ServiceError(str(error), code="invalid_argument") from None


@dataclass(frozen=True)
class Published:
    """A service published on chain, as :func:`discover` finds it."""

    netuid: int
    hotkey: str
    url: str
    service: Optional[Service] = None  # None when it cannot be read
    problem: str = ""  # why it cannot be used, as when it offers no operation
    owner: bool = False  # published by the subnet owner's hotkey, not a validator's


async def discover(
    client,
    netuid: Optional[int] = None,
    *,
    select: Optional[Callable[[Published], Any]] = None,
) -> list:
    """Read the services published on ``netuid``, or on every subnet, as
    :class:`Published`, or as what ``select`` makes of each, to keep only what a
    caller needs."""
    snapshot, local = await asyncio.gather(client.at(), _on_local_chain(client))
    if netuid is None:
        rows = await snapshot.query_map(storage.SubtensorModule.Services)
        netuids = sorted({int(n) for (n, _), _ in rows})
    else:
        netuids = [netuid]
    listings = await asyncio.gather(*(snapshot.read("services", netuid=n) for n in netuids))
    entries = [
        (n, hotkey, entry["url"], entry["owner"])
        for n, published in zip(netuids, listings)
        for hotkey, entry in published.items()
    ]

    limit = asyncio.Semaphore(8)

    async def read(n: int, hotkey: str, url: str, owner: bool):
        try:
            async with limit:
                service = await _threaded(_fetch_service, n, hotkey, url, local)
        except Exception as error:  # one service's failure is never the listing's
            problem = _line(str(error)) or type(error).__name__
            item = Published(n, hotkey, url, problem=problem, owner=owner)
        else:
            problem = (
                ""
                if service.operations
                else f"offers no operation ({len(service.skipped)} not offered)"
            )
            item = Published(
                n,
                hotkey,
                url,
                dataclasses.replace(service, owner=owner),
                problem=problem,
                owner=owner,
            )
        return select(item) if select else item

    return await asyncio.gather(*(read(*entry) for entry in sorted(entries)))


async def _on_local_chain(client) -> bool:
    """Whether the chain is a localnet on this machine, whose services may use it and
    private hosts. Mainnet, testnet or a devnet through a local node or tunnel is
    not: only a localnet spec has the chain type ``Local``, and the client may move
    to any endpoint it is given."""
    substrate = client._substrate
    endpoints = [
        client.endpoint,
        *getattr(substrate, "fallback_endpoints", []),
        *getattr(substrate, "archive_endpoints", []),
    ]
    if not all(map(_is_local, endpoints)):
        return False
    return await substrate.chain_type() == "Local"


def _plain_str(text: str) -> str:
    if text.isprintable() or text.replace("\n", "").replace("\t", "").isprintable():
        return text
    return "".join(ch for ch in text if ch in "\n\t" or unicodedata.category(ch)[0] != "C")


def _plain(value: Any) -> Any:
    """``value`` with control and format characters removed from every string value. A
    spec's text reaches people and agents, and these hide or reorder what they read:
    bidi overrides, zero-width characters, the invisible tag characters. Keys stay as
    they are, so distinct fields stay distinct."""
    if isinstance(value, str):
        return _plain_str(value)
    if not isinstance(value, (dict, list)):
        return value
    root: Any = {} if isinstance(value, dict) else []
    stack: list[tuple[Any, Any]] = [(value, root)]
    while stack:
        src, dst = stack.pop()
        if isinstance(src, dict):
            for key, item in src.items():
                if isinstance(item, str):
                    dst[key] = _plain_str(item)
                elif isinstance(item, dict):
                    child: Any = {}
                    dst[key] = child
                    stack.append((item, child))
                elif isinstance(item, list):
                    child = []
                    dst[key] = child
                    stack.append((item, child))
                else:
                    dst[key] = item
        else:
            for item in src:
                if isinstance(item, str):
                    dst.append(_plain_str(item))
                elif isinstance(item, dict):
                    child = {}
                    dst.append(child)
                    stack.append((item, child))
                elif isinstance(item, list):
                    child = []
                    dst.append(child)
                    stack.append((item, child))
                else:
                    dst.append(item)
    return root


def _fetch_service(netuid: Optional[int], hotkey: Optional[str], url: str, local: bool) -> Service:
    try:
        return _service(netuid, hotkey, url, local)
    except ValueError as error:  # a url the service wrote that is not one
        raise ServiceError(f"the service at {url} has a bad url: {error}") from None


def _service(netuid: Optional[int], hotkey: Optional[str], url: str, local: bool) -> Service:
    metadata = _document(netuid, hotkey, url, local)
    named = _spec_urls(metadata.document, metadata.document_url)
    operations: dict[str, Operation] = {}
    skipped: list[Skipped] = []
    tags: dict[str, str] = {}
    loaded: list[str] = []
    endpoint = metadata._keys_endpoint
    gateways: Optional[dict[str, set[str]]] = {} if isinstance(endpoint, str) and endpoint else None
    remaining_bytes = MAX_SPEC_BYTES
    nodes = [MAX_YAML_NODES]
    deadline = time.monotonic() + TIMEOUT
    failure: Optional[Exception] = None
    for spec_url in named:
        # A spec that cannot be read loses only its own operations.
        try:
            if remaining_bytes <= 0:
                raise ServiceError(
                    "the combined OpenAPI specs are too large", code="limit_exceeded"
                )
            timeout = deadline - time.monotonic()
            if timeout <= 0:
                raise ServiceError("timed out reading the service's OpenAPI specs", code="timeout")
            response = _fetch(spec_url, "the OpenAPI spec", local, timeout, remaining_bytes)
            # Counted whether or not it reads as a spec, as it was held to be read.
            remaining_bytes -= len(response.content)
            spec = _Spec(_json_object(response, spec_url, "the OpenAPI spec", nodes))
            spec_url = response.url or spec_url
            excluded, complete = _operations(spec, spec_url, local, operations, gateways)
            skipped.extend(excluded)
            if not complete:
                gateways = None
        except (ServiceError, ValueError) as error:
            if len(named) == 1:
                raise
            failure = failure or error
            skipped.append(Skipped("", _line(spec_url), "", _line(str(error))))
            gateways = None
            continue
        loaded.append(spec_url)
        for tag in _list(spec.get("tags")):
            if isinstance(tag, dict) and isinstance(tag.get("name"), str):
                tags.setdefault(tag["name"], _text(tag.get("description")))
    if not loaded:
        raise ServiceError(
            f"none of the specs {url} names can be read: {skipped[0].reason}",
            status=getattr(failure, "status", None),
            code=getattr(failure, "code", "unusable"),
        )
    return Service(
        **vars(metadata),
        operations=operations,
        tags=tags,
        skipped=tuple(skipped),
        spec_urls=tuple(loaded),
        _gateways=gateways,
    )


def _document(
    netuid: Optional[int], hotkey: Optional[str], url: str, local: bool
) -> ServiceDocument:
    try:
        response = _fetch(url, "the services document", local)
        document = _json_object(response, url, "the services document")
        document_url = response.url or url
        netuid, hotkey = _publisher(document, url, netuid, hotkey)
        payment = _gamma_payment(document, document_url)
        balance = payment.get("balance")
        if not isinstance(balance, str) or not balance:
            raise ServiceError(f"the gamma payment in {document_url} has no balance url")
        balance = _checked_url(urllib.parse.urljoin(document_url, balance), "the balance", local)
    except ValueError as error:
        raise ServiceError(f"the service at {url} has a bad url: {error}") from None
    return ServiceDocument(
        netuid=netuid,
        hotkey=hotkey,
        url=url,
        name=(_text(document.get("name"))[:MAX_NAME_LENGTH] or url[:MAX_NAME_LENGTH]),
        description=_text(document.get("description")),
        balance_url=balance,
        document_url=document_url,
        document=document,
        local=local,
        _keys_endpoint=payment.get("keys"),
    )


def _publisher(
    document: Mapping[str, Any], url: str, netuid: Optional[int], hotkey: Optional[str]
) -> tuple[int, str]:
    """The one publisher in the document that has ``netuid`` and ``hotkey``, when given."""
    listed = {
        (p["netuid"], p["hotkey"]): None
        for p in _list(document.get("publishers"))
        if isinstance(p, dict)
        and type(p.get("netuid")) is int
        and 0 <= p["netuid"] <= 65535
        and isinstance(p.get("hotkey"), str)
        # An address has 48 characters, and Base58 takes time by the square of its text.
        and len(p["hotkey"]) <= 48
        and is_bittensor_address(p["hotkey"])
        and netuid in (None, p["netuid"])
        and hotkey in (None, p["hotkey"])
    }
    if len(listed) == 1:
        return next(iter(listed))
    if listed:
        raise ServiceError(
            f"the document at {url} lists {len(listed)} publishers; name one by its netuid "
            "and hotkey: " + ", ".join(f"{n} {h}" for n, h in listed),
            code="ambiguous",
        )
    which = " ".join(
        part
        for part in (
            f"netuid {netuid}" if netuid is not None else "",
            f"hotkey {hotkey}" if hotkey else "",
        )
        if part
    )
    problem = f"the document at {url} does not list {which or 'a publisher'} in publishers"
    raise _Unlisted(problem) if which else ServiceError(problem)


def _gamma_payment(document: Mapping[str, Any], url: str) -> dict:
    payments = document.get("payments")
    for payment in payments if isinstance(payments, list) else []:
        if (
            isinstance(payment, dict)
            and payment.get("type") == "gamma"
            and payment.get("signature") == http_auth.PROTOCOL
        ):
            return payment
    raise ServiceError(f"the document at {url} has no gamma payment signed with btauth/1")


def _spec_urls(document: Mapping[str, Any], url: str) -> list[str]:
    """The urls of the OpenAPI specs the document names, each once."""
    specs: dict[str, None] = {}
    services = document.get("services")
    for service in services if isinstance(services, list) else []:
        if not isinstance(service, dict):
            continue
        if service.get("type") not in ("openapi", "http"):
            continue
        # An openapi service's endpoint is its spec unless it names the spec apart.
        spec = service.get("spec")
        if not isinstance(spec, str) and service.get("type") == "openapi":
            spec = service.get("endpoint")
        if isinstance(spec, str):
            specs[urllib.parse.urljoin(url, spec)] = None
            if len(specs) > MAX_SPECS:
                raise ServiceError(
                    f"the document at {url} names more than {MAX_SPECS} OpenAPI specs",
                    code="limit_exceeded",
                )
    if not specs:
        raise ServiceError(f"the document at {url} names no OpenAPI spec")
    return list(specs)


class _Unlisted(ServiceError):
    """The document does not list the publisher it was read for."""


class _Unusable(Exception):
    """Why an operation cannot be offered."""


class _Spent(Exception):
    """A budget is used up: the rest of what it is for is not read."""


def _operations(
    spec: _Spec,
    spec_url: str,
    local: bool,
    operations: dict[str, Operation],
    gateways: Optional[dict[str, set[str]]],
) -> tuple[list[Skipped], bool]:
    """Add the operations of ``spec`` to ``operations``, by names and tool names of
    their own among them, and return those it does not offer, and why. Reading ends
    where the spec's budget does, and what is left of the spec is one of those."""
    version = spec.get("openapi")
    if isinstance(version, float):  # YAML reads an unquoted 3.1 as a number
        version = str(version)
    if not isinstance(version, str) or not version.startswith("3."):
        found = (
            f"swagger {spec['swagger']!r}"
            if "swagger" in spec
            else f"openapi {version!r}"
            if version is not None
            else "no openapi version"
        )
        raise ServiceError(f"{spec_url} is not an OpenAPI 3 spec ({found})")
    budget = spec.budget
    skipped: list[Skipped] = []

    def leave_out(entry: Skipped) -> None:
        _charge(budget, _node_cost(entry.reason))
        skipped.append(entry)

    try:
        # A spec is refused whole when its own server cannot be used.
        _checked_url(_server(spec_url, budget, spec), "the API", local)
        schemes = _get(spec, "components", "securitySchemes")
        # A scheme is read once, however many requirements name it: the btauth/1 header
        # it is, "" when it is none, and whether only another credential meets it.
        headers: dict[str, str] = {}
        others: set[str] = set()
        bearer: set[str] = set()
        for name, scheme in schemes.items() if isinstance(schemes, dict) else []:
            scheme = _deref(spec, scheme, budget)
            headers[name] = _btauth_header(scheme)
            kind = _get(scheme, "type")
            if isinstance(kind, str) and kind in _FOREIGN_SCHEMES and not headers[name]:
                others.add(name)
            protocol = _get(scheme, "scheme")
            if (
                gateways is not None
                and kind == "http"
                and (
                    isinstance(protocol, str)
                    and len(protocol) == 6
                    and protocol.lower() == "bearer"
                )
            ):
                bearer.add(name)

        def btauth(requirement: Any) -> bool:
            """A requirement of btauth/1 headers alone, in one scheme or split over several."""
            if not isinstance(requirement, dict) or not requirement:
                return False
            names = [headers.get(name) for name in requirement]
            return http_auth.HEADER_SIGNATURE.lower() in names and all(names)

        def foreign(requirement: Any) -> bool:
            """A requirement that takes another credential, as a bearer token, OAuth or
            an API key, whatever it takes beside it."""
            return isinstance(requirement, dict) and not others.isdisjoint(requirement)

        declared = http_auth.HEADER_SIGNATURE.lower() in headers.values()
        root_security = spec.get("security")
        commands = {name for op in operations.values() for name in (op.command, op.tool_name)}
        paths = spec.get("paths")
        for path, own in paths.items() if isinstance(paths, dict) else []:
            path = str(path)
            _charge(budget, 1)
            try:
                item = _deref(spec, own, budget, strict=True)
            except ServiceError as error:
                leave_out(Skipped("", _line(path), "", str(error)))
                continue
            if not isinstance(item, dict):
                continue
            if item is not own and len(own) > 1:  # what stands beside the reference, as its servers
                _charge(budget, len(item) + len(own))
                item = {**item, **own}
            for method in _METHODS:
                op = item.get(method)
                if not isinstance(op, dict):
                    continue
                op_id, tags = op.get("operationId"), _list(op.get("tags"))
                # An operation is charged for what it keeps, itself and its texts.
                _charge(
                    budget,
                    _OPERATION_NODES
                    + len(tags)
                    + _node_cost(path, op_id, op.get("summary"), op.get("description")),
                )
                name = f"{method.upper()} {path}"
                op_id = op_id.strip() if isinstance(op_id, str) and _kebab(op_id) else name
                given = "" if op_id == name else _line(op_id)
                skip = functools.partial(Skipped, method.upper(), _line(path), given)
                try:
                    if not path.startswith("/") or "?" in path or "#" in path:
                        raise _Unusable("has a path that does not start with / or holds ? or #")
                    advertised_security = op.get("security", root_security)
                    security = advertised_security
                    if not isinstance(security, list):  # malformed, so as if it said nothing
                        security = root_security if isinstance(root_security, list) else None
                    requirements = security or []
                    _charge(budget, len(requirements))
                    _charge(budget, sum(len(r) for r in requirements if isinstance(r, dict)))
                    anonymous = not requirements or {} in requirements
                    api_url = _checked_url(
                        _server(spec_url, budget, op, item, spec), "the API", local
                    )
                    if gateways is not None and bearer and method == "post":
                        gateway = _gateway_base(api_url, path)
                        if (
                            gateway is not None
                            and isinstance(advertised_security, list)
                            and any(
                                isinstance(r, dict)
                                and len(r) == 1
                                and not bearer.isdisjoint(r)
                                and next(iter(r.values())) == []
                                for r in advertised_security
                            )
                        ):
                            tool, base = gateway
                            gateways.setdefault(tool, set()).add(base)
                    inputs, body_input, body_type, body_kind = _inputs(
                        spec,
                        itertools.chain(_list(item.get("parameters")), _list(op.get("parameters"))),
                        op,
                        budget,
                        path,
                    )
                    if any(btauth(r) for r in requirements):
                        auth = "optional" if anonymous else "hotkey"
                    elif not declared:
                        # Without the scheme, an operation not marked open is signed, or
                        # signed when it can be, unless every way to call it takes another
                        # credential.
                        if security == []:
                            auth = "open"
                        elif any(map(foreign, requirements)) and all(
                            r == {} or foreign(r) for r in requirements
                        ):
                            if not anonymous:
                                raise _Unusable("needs credentials other than btauth/1")
                            auth = "open"
                        else:
                            auth = "optional" if {} in requirements else "hotkey"
                    elif anonymous:
                        auth = "open"
                    else:
                        raise _Unusable("needs credentials other than btauth/1")
                except (_Unusable, ServiceError) as reason:
                    leave_out(skip(str(reason)))
                    continue
                except ValueError as error:
                    leave_out(skip(f"has a bad url: {_line(str(error))}"))
                    continue
                except _Spent:
                    raise
                except Exception:  # whatever else the spec gets wrong is this operation's
                    leave_out(skip("has a malformed definition"))
                    continue
                # A name another operation has, or writes the same way, goes by its method
                # and path instead, and one whose method and path are taken too is left
                # out, so every operation is called by a name of its own.
                command = _kebab(op_id)
                if command in commands:
                    op_id, command = name, _kebab(name)
                    if command in commands:
                        leave_out(skip("has a name another operation goes by"))
                        continue
                operation = Operation(
                    id=op_id,
                    method=method.upper(),
                    path=path,
                    auth=auth,
                    summary=_text(op.get("summary")),
                    description=_text(op.get("description")),
                    inputs=inputs,
                    api_url=api_url,
                    body_input=body_input,
                    body_type=body_type,
                    body_kind=body_kind,
                    tags=tuple(tag for tag in tags if isinstance(tag, str)),
                    spec=spec,
                )
                # A shortened tool name can be another operation's name.
                if operation.tool_name in commands:
                    leave_out(skip("has a tool name another operation goes by"))
                    continue
                commands.update((command, operation.tool_name))
                operations[op_id] = operation
    except _Spent:
        skipped.append(
            Skipped(
                "",
                _line(spec_url),
                "",
                "is past what one spec may define, so the rest of it is not read",
            )
        )
        return skipped, False
    return skipped, True


def _btauth_header(scheme: Any) -> str:
    """The lowercase header name of a btauth/1 ``apiKey`` scheme, else ""."""
    if isinstance(scheme, dict) and scheme.get("type") == "apiKey" and scheme.get("in") == "header":
        name = str(scheme.get("name", "")).lower()
        return name if name in _BTAUTH_HEADERS else ""
    return ""


def _gateway_base(server: str, path: str) -> Optional[tuple[str, str]]:
    if not path.endswith(("/messages", "/chat/completions")):
        return None
    if re.search(r"[^!-~]|[?#\\{}]", server + path):
        return None
    split = urllib.parse.urlsplit(server)
    if split.scheme != "https" and not _is_local(server):
        return None
    endpoint = split.path.rstrip("/") + path
    host = split.hostname or ""
    host = f"[{host}]" if ":" in host else host
    port = split.port
    if port is not None and port != (443 if split.scheme == "https" else 80):
        host = f"{host}:{port}"
    for tool, suffix in (("claude-code", "/v1/messages"), ("openai", "/chat/completions")):
        if endpoint.endswith(suffix):
            base = split._replace(netloc=host, path=endpoint[: -len(suffix)])
            return tool, urllib.parse.urlunsplit(base)
    return None


def _server(spec_url: str, budget: list, *nodes: Any) -> str:
    """The first server of the first of ``nodes`` that names any, with its variables
    at their defaults, as a url; ``/`` from the spec when none does, as OpenAPI says."""
    servers = next(
        (n["servers"] for n in nodes if isinstance(n, dict) and _list(n.get("servers"))),
        [{"url": "/"}],
    )
    first = servers[0] if isinstance(servers[0], dict) else {}
    url, variables = first.get("url"), first.get("variables")
    if not isinstance(url, str):
        raise ServiceError(f"{spec_url} has a server without a url")
    _charge(budget, _node_cost(url))

    def default(match: re.Match) -> str:
        variable = _get(variables, match.group(1))
        value = _get(variable, "default")
        if not isinstance(value, str):
            choices = _list(_get(variable, "enum"))
            value = choices[0] if choices and isinstance(choices[0], str) else None
        if value is None:
            raise ServiceError(
                f"{spec_url} has a server variable {match.group(1)!r} with no default"
            )
        _charge(budget, _node_cost(value))
        return value

    return urllib.parse.urljoin(spec_url, re.sub(r"\{([^{}]*)\}", default, url))


def _list(value: Any) -> list:
    return value if isinstance(value, list) else []


def _inputs(
    spec, parameters: Iterable, op: Mapping[str, Any], budget: list, path: str
) -> tuple[tuple[Input, ...], Optional[Input], str, str]:
    """An operation's inputs, each with a name of its own, its body as one input, and
    the Content-Type and kind of its body, all charged to the spec's ``budget``."""
    # Operation-level definitions override path-level parameters.
    definitions = {}
    for raw in parameters:
        param = _deref(spec, raw, budget, strict=True)
        name, location = _get(param, "name"), _get(param, "in")
        _charge(budget, _node_cost(name, _get(param, "description")))
        if isinstance(name, str) and location in ("path", "query", "header", "cookie"):
            definitions[(name, location)] = param
    _charge(budget, path.count("{"))
    in_path = set(re.findall(r"\{([^{}]*)\}", path))
    params: list[Input] = []
    for (name, location), param in definitions.items():
        if location == "header" and name.lower() in _BTAUTH_HEADERS:
            continue
        if (location == "path" and name not in in_path) or (
            location == "header" and not (_TOKEN.fullmatch(name) and _sendable_header(name))
        ):
            continue  # nowhere to send it, or a header the client writes itself
        style = "form" if location == "query" else "simple"
        required = location == "path" or bool(param.get("required"))
        if location == "cookie" or "content" in param or param.get("style", style) != style:
            if not required:
                continue  # the operation works without it
            raise _Unusable(f"takes the {location} parameter {name!r} in a way clients do not send")
        schema = _deref(spec, param.get("schema") or {}, budget, beside=True, strict=True)
        explode = param.get("explode")
        params.append(
            Input(
                name=name,
                location=location,
                required=required,
                description=_text(param.get("description")),
                schema=schema if isinstance(schema, dict) else {},
                explode=explode if isinstance(explode, bool) else style == "form",
            )
        )
    declared = {item.name for item in params if item.location == "path"}
    for name in sorted(in_path - declared):  # a path parameter the spec forgot to declare
        params.append(Input(name, "path", True, "", {"type": "string"}))
    body = _deref(spec, op.get("requestBody"), budget, strict=True)
    content = body.get("content") if isinstance(body, dict) else None
    body_required = isinstance(body, dict) and bool(body.get("required"))
    fields: list[Input] = []
    body_type, kind, body_input = "", "json", None
    if isinstance(content, dict) and content:
        _charge(budget, len(content) + _node_cost(*content, body.get("description")))
        key, body_type, kind = _media(content)
        media = content[key] if isinstance(content[key], dict) else {}
        if kind in ("form", "multipart") and media.get("encoding"):
            raise _Unusable("encodes its body's fields in a way clients do not send")
        schema = _deref(spec, media.get("schema", {}), budget, beside=True, strict=True)
        if schema is False:
            schema = {"not": {}}
        elif schema is True or not isinstance(schema, dict):
            schema = {}
        properties, required_fields = (
            _object(spec, schema, budget) if kind != "raw" else None
        ) or ({}, set())
        for name, raw in properties.items():
            prop = _deref(spec, raw, budget, beside=True, strict=True)
            prop = prop if isinstance(prop, dict) else {}
            _charge(budget, _node_cost(name, prop.get("description")))
            if not isinstance(name, str) or True in (prop.get("readOnly"), _get(raw, "readOnly")):
                continue
            fields.append(
                Input(
                    name=name,
                    location="field",
                    required=body_required and name in required_fields,
                    required_in_body=name in required_fields,
                    description=_text(prop.get("description")),
                    schema=prop,
                    binary=kind == "multipart" and _is_binary(spec, raw, budget),
                )
            )
        file = kind == "raw" and _is_binary(spec, schema, budget)
        binary = kind == "raw" and (file or not _is_text(body_type))
        if binary and not file:
            _charge(budget, len(schema))
            schema = {"type": "string", "format": "binary", **schema}
        body_input = Input(
            "body", "body", body_required, _text(body.get("description")), schema, binary=binary
        )
    # A body whose fields do not each have a name of their own is taken whole.
    commands = [item.command for item in (*params, *fields)]
    if kind != "multipart" and len(set(commands)) < len(commands):
        fields = []
    whole = [] if fields or body_input is None else [body_input]
    return tuple(_named([*params, *fields, *whole])), body_input, body_type, kind


def _named(inputs: list[Input]) -> list[Input]:
    """``inputs`` by where they go, each with a name of its own: an operation two of
    whose inputs share a name, or write it the same way (``gpuType`` and
    ``gpu_type``), is not offered."""
    order = {"path": 0, "query": 1, "header": 2, "field": 3, "body": 3}
    commands: set[str] = set()
    for item in inputs:
        if item.command in commands:
            raise _Unusable(f"has two inputs that go by {item.command or item.name!r}")
        commands.add(item.command)
    return sorted(inputs, key=lambda i: order[i.location])


def _media(content: Mapping[str, Any]) -> tuple[str, str, str]:
    """Which of a body's media types to send, the Content-Type it goes as, and its kind:
    JSON first, then a form, then multipart, else the first as bytes or text."""
    kinds = [key for key in content if isinstance(key, str)]
    defaults = {
        "json": _JSON,
        "form": "application/x-www-form-urlencoded",
        "multipart": "multipart/form-data",
    }
    for kind, fits in (
        ("json", _is_json),
        ("form", lambda t: _base_type(t) == "application/x-www-form-urlencoded"),
        ("multipart", lambda t: _base_type(t).startswith("multipart/")),
    ):
        for key in kinds:
            if fits(key):
                sent = _base_type(key) if kind == "multipart" else key.strip()
                return key, sent if _header_safe(sent) else defaults[kind], kind
    key = kinds[0] if kinds else next(iter(content))
    sent = str(key).strip()
    if "*" in sent or "/" not in sent or not _header_safe(sent):
        sent = "application/octet-stream"
    return key, sent, "raw"


def _base_type(media_type: str) -> str:
    return media_type.split(";")[0].strip().lower()


def _header_safe(text: str) -> bool:
    return text.isprintable() and text.isascii()


def _is_text(media_type: str) -> bool:
    kind = _base_type(media_type)
    return (
        kind.startswith("text/")
        or _is_json(kind)
        or kind.endswith(
            ("+xml", "/xml", "+yaml", "/yaml", "/x-yaml", "/csv", "ndjson", "jsonl", "jsonlines")
        )
        or kind in ("application/javascript", "application/graphql", "application/sql")
    )


def _is_binary(spec, schema: Any, budget: list, depth: int = 0) -> bool:
    """Whether a schema describes a file: ``format: binary``, a ``contentMediaType``
    without an encoding, or an array of them, with a reference read as its target,
    whatever stands beside it, and a nullable ``anyOf`` or ``oneOf`` as its one
    other choice."""
    schema = _deref(spec, schema, budget, strict=True)
    if not isinstance(schema, dict) or depth > RESOLVE_DEPTH:
        return False
    if schema.get("format") == "binary":
        return True
    if "contentMediaType" in schema and "contentEncoding" not in schema:
        return True
    if schema.get("type") == "array":
        return _is_binary(spec, schema.get("items"), budget, depth + 1)
    for key in ("anyOf", "oneOf"):
        choices = _choices(spec, schema, key, budget)
        if len(choices) == 1:
            return _is_binary(spec, choices[0], budget, depth + 1)
    return False


def _choices(spec, schema: Mapping[str, Any], key: str, budget: list) -> list:
    """The choices of a schema's ``anyOf`` or ``oneOf`` other than null."""
    listed = _list(schema.get(key))
    _charge(budget, len(listed))
    return [c for c in listed if _get(_deref(spec, c, budget), "type") != "null"]


def _object(spec, schema: Any, budget: list, depth: int = 0) -> Optional[tuple[dict, set]]:
    """The fields of an object schema and which are required, with ``allOf`` merged and
    a nullable ``anyOf`` or ``oneOf`` read as its one other choice; None when it is
    not an object or is one of several shapes."""
    schema = _deref(spec, schema, budget, beside=True, strict=True)
    _charge(budget, 1)
    if not isinstance(schema, dict) or depth > RESOLVE_DEPTH:
        return None
    kind = schema.get("type")
    if kind is not None and kind != "object" and not (isinstance(kind, list) and "object" in kind):
        return None
    own = schema.get("properties")
    own = own if isinstance(own, dict) else {}
    names, parts = _list(schema.get("required")), _list(schema.get("allOf"))
    _charge(budget, len(own) + len(names) + len(parts))
    _charge(budget, _node_cost(*names))
    properties = dict(own)
    required = {n for n in names if isinstance(n, str)}
    parts = list(parts)
    for key in ("anyOf", "oneOf"):
        choices = _choices(spec, schema, key, budget)
        if len(choices) > 1:
            return None
        parts.extend(choices)
    for part in parts:
        fields = _object(spec, part, budget, depth + 1)
        if fields is None:
            return None
        _charge(budget, len(fields[0]) + len(fields[1]))
        properties.update(fields[0])
        required |= fields[1]
    return properties, required


def _more_fields(op: Operation) -> Any:
    """What the body takes beyond the operation's inputs: the ``additionalProperties`` its
    schema sets, ``true`` or a schema, when it is taken as fields, and ``False`` otherwise."""
    body = op.body_input
    if body is None or body in op.inputs:
        return False
    more = body.schema.get("additionalProperties")
    return more if more is True or isinstance(more, dict) else False


def _did_you_mean(wanted: str, names: Iterable[str]) -> str:
    """The names that hold ``wanted`` or are close to it, as the end of an error."""
    names = list(names)
    close = [n for n in names if wanted and wanted in n][:3] or difflib.get_close_matches(
        wanted, names, n=3
    )
    return f"; did you mean {', '.join(close)}?" if close else ""


def _own_names(op: Operation, inputs: Mapping[str, Any]) -> dict[str, Any]:
    """``inputs`` by the operation's own names for them, each given once."""
    known = {i.name: i for i in op.inputs}
    closed = _more_fields(op) is False
    # A body that takes other names as fields takes its inputs by their own names only.
    by_command = {i.command: i.name for i in known.values() if i.command} if closed else {}
    given: dict[str, Any] = {}
    for name, value in inputs.items():
        name = name if name in known else by_command.get(_kebab(str(name)), name)
        if name not in known and closed:
            hint = _did_you_mean(str(name), known)
            raise ServiceError(f"{op.id} has no input {name!r}{hint}", code="invalid_argument")
        if name in given:
            raise ServiceError(f"{op.id} received {name!r} twice", code="invalid_argument")
        given[name] = value
    return given


def _request(op: Operation, inputs: Mapping[str, Any], body: Any = _NOT_GIVEN):
    if not isinstance(inputs, Mapping):
        raise ServiceError(
            f"{op.id} takes its inputs as a mapping of names to values", code="invalid_argument"
        )
    known = {i.name: i for i in op.inputs}
    inputs = given = _own_names(op, inputs)
    for name, value in given.items():
        item = known.get(name)
        if item is None or item.binary:
            continue  # a file
        if value is None and item.location not in ("body", "field"):
            continue  # a parameter left out
        if item.location == "body" and op.body_kind == "raw":
            continue  # sent as it is
        schema = op._schemas[name]
        if not _fits(schema, value):
            raise ServiceError(
                f"{op.id} takes {name!r} as {_placeholder(schema)}", code="invalid_argument"
            )
    if op.body_input is not None and op.body_input in op.inputs and op.body_input.name in given:
        if body is not _NOT_GIVEN:
            raise ServiceError(f"{op.id} received its body twice", code="invalid_argument")
        body = given.pop(op.body_input.name)
    raw = body is not _NOT_GIVEN
    body_inputs = {i.name for i in op.inputs if i.location in ("body", "field")}
    body_inputs.update(name for name in inputs if name not in known)
    if raw and (not op.body_type or body_inputs.intersection(inputs)):
        raise ServiceError(
            f"{op.id} cannot take a separate body with these inputs", code="invalid_argument"
        )
    if raw and op.body_input is not None and op.body_kind != "raw" and not op.body_input.binary:
        body_schema = op._body_schema
        if not _fits(body_schema, body):
            raise ServiceError(
                f"{op.id} takes {op.body_input.name!r} as {_placeholder(body_schema)}",
                code="invalid_argument",
            )
        if isinstance(body, Mapping):
            for name, value in body.items():
                item = known.get(name)
                if item is None or item.location != "field" or item.binary:
                    continue
                schema = op._schemas[name]
                if not _fits(schema, value):
                    raise ServiceError(
                        f"{op.id} takes {name!r} as {_placeholder(schema)}",
                        code="invalid_argument",
                    )
        elif any(i.location == "field" for i in op.inputs) and not (
            body is None and _nullable(body_schema)
        ):
            raise ServiceError(
                f"{op.id} takes {op.body_input.name!r} as OBJECT", code="invalid_argument"
            )
    body_required = op.body_input is not None and op.body_input.required
    with_body = body_required or bool(body_inputs.intersection(inputs))
    required = [
        i
        for i in op.inputs
        if (i.required or (with_body and i.required_in_body))
        and not (raw and i.name in body_inputs)
    ]
    for item in required:
        if item.name not in inputs:
            for key in ("const", "default"):
                if key in item.schema:
                    inputs[item.name] = item.schema[key]
                    break
    missing = [i.name for i in required if inputs.get(i.name) is None and i.location != "field"]
    missing += [i.name for i in required if i.location == "field" and i.name not in inputs]
    if raw and isinstance(body, Mapping):  # a whole body needs the fields its schema requires
        missing += [
            i.name
            for i in op.inputs
            if i.location == "field" and i.required_in_body and i.name not in body
        ]
    if missing:
        raise ServiceError(
            f"{op.id} needs {', '.join(map(repr, missing))}", code="invalid_argument"
        )
    path = op.path
    query: list[str] = []
    headers = {"User-Agent": _USER_AGENT}
    fields: dict[str, Any] = {}
    whole: Any = body
    for item in op.inputs:
        if item.name not in inputs:
            continue
        value = inputs[item.name]
        if item.location == "field":
            fields[item.name] = value
        elif item.location == "body":
            whole = value
        elif value is None:  # a parameter left out
            continue
        elif item.location == "path":
            text = _simple(item, value, _encoded)
            if text in ("", ".", ".."):  # each would reach another route
                raise ServiceError(
                    f"{op.id} cannot take {text!r} as {item.name}", code="invalid_argument"
                )
            path = path.replace("{" + item.name + "}", text)
        elif item.location == "query":
            query.extend(_pairs(item.name, item.explode, value))
        else:
            headers[item.name] = _header_text(item, _simple(item, value, _text_of))
    fields.update((name, value) for name, value in inputs.items() if name not in known)
    data = b""
    if whole is not _NOT_GIVEN or fields or body_required:
        data, content_type = _body(op, fields if whole is _NOT_GIVEN else whole)
        headers["Content-Type"] = content_type
    if "{" in path:
        raise ServiceError(f"{op.id} has a path parameter it does not declare")
    base = urllib.parse.urlsplit(op.api_url)
    full_path = urllib.parse.quote(base.path.rstrip("/") + path, safe="/%!$&'()*+,;=:@-._~")
    query_text = "&".join(part for part in (base.query, "&".join(query)) if part)
    target = full_path + ("?" + query_text if query_text else "")
    url = urllib.parse.urlunsplit((base.scheme, base.netloc, full_path, query_text, ""))
    return op.method, url, target, headers, data


def _fits(schema: Any, value: Any, _depth: int = 0) -> bool:
    """Whether ``value`` is of a type and a choice ``schema`` allows, and each item of
    an array is. What JSON has no type for is not checked."""
    if _depth > RESOLVE_DEPTH:
        return True
    if value is None and _nullable(schema):
        return True
    types = _types(schema)
    if types == {"array"} and isinstance(value, (list, tuple)):
        items = _items(schema)
        return all(_fits(items, each, _depth + 1) for each in value)
    kind = _json_type(value)
    if kind is None:
        return True
    whole = kind == "integer" or (kind == "number" and value.is_integer())
    if types and not (kind in types or (whole and types & {"integer", "number"})):
        return False
    enum = _enum(schema)
    # JSON numbers are equal by value, 1 and 1.0, but true is not 1.
    return not enum or any(
        value == choice and isinstance(value, bool) == isinstance(choice, bool) for choice in enum
    )


def _types(schema: Any, _depth: int = 0) -> set[str]:
    """The JSON types a schema allows, without null."""
    if not isinstance(schema, dict) or _depth > RESOLVE_DEPTH:
        return set()
    kind = schema.get("type")
    kinds = kind if isinstance(kind, list) else [kind]
    types = {t for t in kinds if isinstance(t, str)}
    for key in ("anyOf", "oneOf", "allOf"):
        for sub in _list(schema.get(key)):
            types |= _types(sub, _depth + 1)
    if not types and isinstance(schema.get("enum"), list):
        types = {_json_type(v) for v in schema["enum"]}
    if not types and "const" in schema:
        types = {_json_type(schema["const"])}
    if not types and isinstance(schema.get("properties"), dict):
        types = {"object"}
    types.discard("null")
    return types


def _json_type(value: Any) -> Optional[str]:
    """The JSON type of a value, None when JSON has none for it."""
    if value is None:
        return "null"
    for kind, name in (
        (bool, "boolean"),
        (int, "integer"),
        (float, "number"),
        (str, "string"),
        ((list, tuple), "array"),
        (Mapping, "object"),
    ):
        if isinstance(value, kind):
            return name
    return None


def _items(schema: Any, _depth: int = 0) -> Any:
    """What the items of an array input are: its ``items``, or those of its one choice
    that is an array, as FastAPI writes a list that may be null."""
    if not isinstance(schema, dict) or _depth > RESOLVE_DEPTH:
        return {}
    if "items" in schema:
        return schema["items"] or {}
    arrays = [
        sub
        for key in ("anyOf", "oneOf", "allOf")
        for sub in _list(schema.get(key))
        if _types(sub, _depth + 1) == {"array"}
    ]
    return _items(arrays[0], _depth + 1) if len(arrays) == 1 else {}


def _nullable(schema: Any, _depth: int = 0) -> bool:
    if not isinstance(schema, dict) or _depth > RESOLVE_DEPTH:
        return False
    kind = schema.get("type")
    return (
        schema.get("nullable") is True
        or kind == "null"
        or (isinstance(kind, list) and "null" in kind)
        or any(
            _nullable(sub, _depth + 1)
            for key in ("anyOf", "oneOf", "allOf")
            for sub in _list(schema.get(key))
        )
    )


def _enum(schema: Any, _depth: int = 0) -> list:
    if not isinstance(schema, dict) or _depth > RESOLVE_DEPTH:
        return []
    values = list(schema["enum"]) if isinstance(schema.get("enum"), list) else []
    if "const" in schema:
        values.append(schema["const"])
    for sub in _list(schema.get("allOf")):
        values.extend(_enum(sub, _depth + 1))
    for key in ("anyOf", "oneOf"):
        branches = [sub for sub in _list(schema.get(key)) if _get(sub, "type") != "null"]
        if branches:
            choices = [_enum(sub, _depth + 1) for sub in branches]
            if not all(choices):
                return values
            values.extend(value for branch in choices for value in branch)
    return [v for v in values if v is not None]


def _placeholder(schema: Any, _depth: int = 0) -> str:
    """How an input's value is written: its choices, TEXT, or JSON of its type."""
    if _depth > RESOLVE_DEPTH:
        return "JSON"
    types = _types(schema)
    if types == {"array"}:
        return _placeholder(_items(schema), _depth + 1) + "…"
    choices = _enum(schema)
    if choices:
        return "|".join(_line(v if isinstance(v, str) else _json_text(v)) for v in choices)
    if "string" in types:
        return "TEXT"
    return "|".join(sorted(_line(t.upper()) for t in types)) or "JSON"


def _text_of(value: Any) -> str:
    """A value as the text of a parameter: ``true`` and ``false`` for booleans, and
    JSON for an object or a list within another."""
    if isinstance(value, bool):
        return "true" if value else "false"
    if value is None:
        return ""
    if isinstance(value, (dict, list, tuple)):
        return _json_text(value)
    return str(value)


def _json_text(value: Any) -> str:
    try:
        return json.dumps(value, separators=(",", ":"), ensure_ascii=False, allow_nan=False)
    except (TypeError, ValueError) as error:
        raise ServiceError(
            f"cannot send {value!r} as JSON: {error}", code="invalid_argument"
        ) from None


def _entries(value: Any) -> list:
    """An object as its names and values in turn, a list as its items, else the value."""
    if isinstance(value, Mapping):
        return [x for pair in value.items() for x in pair]
    if isinstance(value, (list, tuple)):
        return list(value)
    return [value]


def _simple(item: Input, value: Any, text: Callable[[Any], str]) -> str:
    """A path or header parameter as the simple style writes it, each part as ``text``
    writes it: ``k=v,k2=v2`` for an exploded object, else its entries joined."""
    if isinstance(value, Mapping) and item.explode:
        return ",".join(f"{text(k)}={text(v)}" for k, v in value.items())
    return ",".join(map(text, _entries(value)))


def _encoded(value: Any) -> str:
    return urllib.parse.quote(_text_of(value), safe="")


def _pairs(name: str, explode: bool, value: Any) -> list[str]:
    """A query parameter or a form field as the ``name=value`` parts the form style
    writes, each name and value percent-encoded and the commas between them not."""
    if not isinstance(value, (Mapping, list, tuple)):
        return [f"{_encoded(name)}={_encoded(value)}"]
    if explode and isinstance(value, Mapping):
        return [f"{_encoded(k)}={_encoded(v)}" for k, v in value.items() if v is not None]
    if explode:
        return [f"{_encoded(name)}={_encoded(v)}" for v in value]
    return [f"{_encoded(name)}={','.join(map(_encoded, _entries(value)))}"]


def _header_text(item: Input, text: str) -> str:
    if not text.isprintable():
        raise ServiceError(f"{item.name} cannot hold control characters", code="invalid_argument")
    try:
        text.encode("latin-1")
    except UnicodeEncodeError:
        raise ServiceError(
            f"{item.name} is a header, which holds Latin-1 text only", code="invalid_argument"
        ) from None
    return text


def _body(op: Operation, value: Any) -> tuple[bytes, str]:
    """A request body as its operation's kind of body is written, and its Content-Type."""
    if op.body_kind == "raw":
        item = op.body_input
        if item is not None and item.binary:
            return _file(op, item.name, value)[1], op.body_type
        if isinstance(value, (bytes, bytearray, memoryview)):
            return bytes(value), op.body_type
        return ("" if value is None else _text_of(value)).encode(), op.body_type
    if op.body_kind in ("form", "multipart"):
        if not isinstance(value, Mapping):
            raise ServiceError(
                f"{op.id} takes its body as an object of fields", code="invalid_argument"
            )
        if op.body_kind == "form":
            pairs = []
            for key, item in value.items():
                if isinstance(item, Mapping):  # an object field is JSON, as OpenAPI 3.1 sends it
                    item = _text_of(item)
                if item is not None:
                    pairs.extend(_pairs(str(key), True, item))
            return "&".join(pairs).encode(), op.body_type
        return _multipart(op, value)
    return _json_text(value).encode(), op.body_type


def _multipart(op: Operation, value: Mapping) -> tuple[bytes, str]:
    """``multipart/form-data``: a part for each field, and for each item of a list."""
    items = {i.name: i for i in op.inputs if i.location == "field"}
    boundary = secrets.token_hex(16)
    chunks: list[bytes] = []
    for key, field_value in value.items():
        if field_value is None:
            continue
        spec = items.get(key)
        binary = spec is not None and spec.binary
        parts = (
            field_value
            if isinstance(field_value, list) or (isinstance(field_value, tuple) and not binary)
            else [field_value]
        )
        for part in parts:
            disposition = f'form-data; name="{_quoted(str(key))}"'
            kind = ""
            if binary:
                filename, data = _file(op, str(key), part)
                disposition += f'; filename="{_quoted(filename)}"'
                kind = mimetypes.guess_type(filename)[0] or "application/octet-stream"
            elif isinstance(part, (bytes, bytearray, memoryview)):
                data, kind = bytes(part), "application/octet-stream"
            elif isinstance(part, (dict, list, tuple)):
                data, kind = _json_text(part).encode(), _JSON
            else:
                data = _text_of(part).encode()
            head = f"--{boundary}\r\nContent-Disposition: {disposition}\r\n"
            if kind:
                head += f"Content-Type: {kind}\r\n"
            chunks += [head.encode() + b"\r\n", data, b"\r\n"]
    chunks.append(f"--{boundary}--\r\n".encode())
    return b"".join(chunks), f"{op.body_type}; boundary={boundary}"


def _quoted(name: str) -> str:
    """A multipart name or filename within its quotes, as browsers write one."""
    return name.replace('"', "%22").replace("\r", "%0D").replace("\n", "%0A")


def _file(op: Operation, name: str, value: Any) -> tuple[str, bytes]:
    """A file input as its filename and bytes: bytes, a binary file, base64 text, or a
    ``(filename, any of those)`` pair."""
    filename = name
    if isinstance(value, tuple) and len(value) == 2 and isinstance(value[0], str):
        filename, value = value
    elif isinstance(getattr(value, "name", None), str):
        filename = os.path.basename(value.name) or name
    if hasattr(value, "read"):
        value = value.read()
    if isinstance(value, str):
        try:
            value = base64.b64decode(value, validate=True)
        except (binascii.Error, ValueError):
            raise ServiceError(
                f"{op.id} takes {name} as a file: bytes, or base64 text", code="invalid_argument"
            ) from None
    if not isinstance(value, (bytes, bytearray, memoryview)):
        raise ServiceError(
            f"{op.id} takes {name} as a file: bytes, or base64 text", code="invalid_argument"
        )
    return filename, bytes(value)


def _sendable_header(name: str) -> bool:
    lowered = name.lower()
    return lowered not in _RESERVED_HEADERS and not lowered.startswith("x-bittensor-")


def _is_json(media_type: str) -> bool:
    kind = _base_type(media_type)
    return kind == _JSON or kind.endswith("+json")


def _not_json(name: str) -> Any:
    raise ValueError(f"{name} is not JSON")


def _finite(text: str) -> float:
    value = float(text)
    if not math.isfinite(value):
        raise ValueError(f"{text} is past what a JSON number holds")
    return value


def _kebab(name: str) -> str:
    """``name`` as a command line writes it: ``rentBySpec`` and ``rent_by_spec`` are
    ``rent-by-spec``, ``GET /v1/models`` is ``get-v1-models``."""
    name = re.sub(r"([a-z0-9])([A-Z])", r"\1-\2", name)
    return re.sub(r"[^A-Za-z0-9]+", "-", name).strip("-").lower()


def _deref(
    spec: _Spec, node: Any, budget: list, *, beside: bool = False, strict: bool = False
) -> Any:
    """``node``, or the target of the local ``$ref`` it is, followed to the end, each
    step charged to ``budget``. A reference to nothing is an empty object, one that
    says nothing, unless ``strict``, and one to another file, in a loop or past
    ``RESOLVE_DEPTH`` is left as it is, unless ``strict``. With ``beside``, as for a
    schema, what stands beside a reference is kept with it."""
    seen = set()
    while isinstance(node, dict) and isinstance(node.get("$ref"), str):
        ref = node["$ref"]
        if not ref.startswith("#/") and strict:
            raise ServiceError(f"the spec refers to {ref!r} in another file; serve it as one")
        if ref in seen or len(seen) > RESOLVE_DEPTH or not ref.startswith("#/"):
            if strict:
                raise ServiceError(f"the spec's reference {ref!r} loops or goes too deep")
            return node
        seen.add(ref)
        _charge(budget, len(node) if beside else 1)
        kept = _beside(spec, node) if beside else None
        if kept is not None:
            return {"allOf": [{"$ref": ref}, kept]}
        node = _pointer(spec, ref)
        if node is None:
            if strict:
                raise ServiceError(f"the spec has a broken reference {ref!r}")
            return {}
    return node


def _beside(spec: _Spec, node: Mapping[str, Any]) -> Optional[dict]:
    """What stands beside a reference and applies together with its target, as it
    does in 3.1; None when nothing does, or in 3.0, which ignores it."""
    if len(node) > 1 and not str(spec.get("openapi", "")).startswith("3.0."):
        return {k: v for k, v in node.items() if k != "$ref"}
    return None


def _charge(budget: list, nodes: int) -> None:
    """Take ``nodes`` from ``budget[0]`` before they are read, built or kept. Specs
    share by reference, so what is charged is what is reached, however small the spec."""
    budget[0] -= nodes
    if budget[0] < 0:
        raise _Spent


def _definition_name(ref: str) -> str:
    """A tool's $defs name for a reference: a component schema's own name, else a hash,
    as for a name that reads as one."""
    prefix = "#/components/schemas/"
    name = ref[len(prefix) :]
    if (
        ref.startswith(prefix)
        and re.fullmatch(r"[A-Za-z0-9._-]{1,64}", name)
        and not name.startswith("ref-")
    ):
        return name
    return "ref-" + hashlib.sha256(ref.encode()).hexdigest()[:12]


def _pointer(spec: _Spec, ref: str) -> Any:
    """The target of a local reference, None when it has none."""
    known = spec.targets.get(id(ref))
    if known is None:
        target: Any = spec
        # A reference is a url fragment, so its pointer may be percent-encoded (RFC 6901).
        for part in urllib.parse.unquote(ref[2:]).split("/"):
            part = part.replace("~1", "/").replace("~0", "~")
            if (
                isinstance(target, list)
                and part.isascii()
                and part.isdigit()
                # By its digits first: an index can be too long to be a number.
                and len(part) <= len(str(len(target)))
                and int(part) < len(target)
            ):
                target = target[int(part)]
            else:
                target = target.get(part) if isinstance(target, dict) else None
        known = spec.targets[id(ref)] = (ref, target)
    return known[1]


def _node_cost(*nodes: Any) -> int:
    """What ``nodes`` cost together: one node, and a long string among them several."""
    return 1 + sum(len(node) >> 6 for node in nodes if isinstance(node, str))


def _resolve(spec: _Spec, node: Any, budget: list) -> Any:
    """The schema ``node`` with local ``$ref`` replaced by their targets where its type
    and choices are read: itself, its ``items`` and the parts of its ``allOf``,
    ``anyOf`` and ``oneOf``. It spends ``budget[0]`` nodes, and long strings as several,
    so nothing grows past the budget.

    A cyclic or broken ref, and everything past the budget or depth, stays as it is.
    """

    def walk(node: Any, depth: int, seen: frozenset) -> Any:
        # A list or an object is charged for all it holds before it is copied.
        budget[0] -= _node_cost(node) + (len(node) if isinstance(node, (dict, list)) else 0)
        if depth > RESOLVE_DEPTH:
            return {}
        if budget[0] < 0:
            return node
        if isinstance(node, dict):
            ref = node.get("$ref")
            if isinstance(ref, str):
                target = _pointer(spec, ref) if ref.startswith("#/") and ref not in seen else None
                if target is None:
                    return node
                resolved = walk(target, depth + 1, seen | {ref})
                beside = _beside(spec, node)
                if beside is None:
                    return resolved
                return {"allOf": [resolved, walk(beside, depth + 1, seen)]}
            return {
                key: walk(value, depth + 1, seen) if key in _SHAPE_KEYWORDS else value
                for key, value in node.items()
            }
        if isinstance(node, list):
            return [walk(value, depth + 1, seen) for value in node]
        return node

    return walk(node, 0, frozenset())


def _get(node: Any, *keys: str) -> Any:
    for key in keys:
        node = node.get(key) if isinstance(node, dict) else None
    return node


def _text(value: Any) -> str:
    return value.strip() if isinstance(value, str) else ""


def _line(text: str) -> str:
    """``text`` as one printable line."""
    return " ".join("".join(c for c in text if c.isprintable() or c.isspace()).split())


def _checked_url(url: str, what: str, local: bool = False) -> str:
    """``url`` if it may be fetched: https to a public host, or, when ``local``
    (the chain is on this machine), also http and private hosts."""
    if not url.isascii() or any(ch.isspace() or not ch.isprintable() for ch in url):
        raise ServiceError(f"{what} url {url!r} is not a plain url")
    try:
        split = urllib.parse.urlsplit(url)
        host, _ = split.hostname or "", split.port  # either can be malformed
    except ValueError:
        raise ServiceError(f"{what} url {url!r} is not a plain url") from None
    if split.username is not None or split.password is not None or not host:
        raise ServiceError(f"{what} url {url!r} is not a plain url")
    if not local and _is_private(host):
        raise ServiceError(f"{what} url {url!r} is not a public host")
    if split.scheme == "https" or (local and split.scheme == "http"):
        return url
    raise ServiceError(f"{what} url {url!r} must be https")


def _is_local(url: str) -> bool:
    """Whether a url is on this machine, as a localnet's chain endpoint is."""
    try:
        host = urllib.parse.urlsplit(url).hostname or ""
        return host == "localhost" or _is_loopback(host)
    except ValueError:
        return False


def _is_loopback(address: str) -> bool:
    return ipaddress.ip_address(address.split("%")[0]).is_loopback


def _is_private(host: str) -> bool:
    if host == "localhost" or host.endswith(".localhost"):
        return True
    try:
        return not _is_global(host)
    except ValueError:
        return False


class _Redirects(urllib.request.HTTPRedirectHandler):
    """Follow a redirect only for an unsigned GET, and only to an allowed url.

    A signature covers the exact request target, so a signed request is never
    sent anywhere else, and a request with a body is never resent without it.
    """

    max_redirections = 5

    def __init__(self, local: bool):
        super().__init__()
        self.local = local

    def redirect_request(self, req, fp, code, msg, headers, newurl):
        if (
            req.get_method() != "GET"
            or req.data is not None
            or req.get_header(http_auth.HEADER_SIGNATURE.capitalize())
        ):
            return None
        _checked_url(newurl, "a redirect", self.local)
        new = super().redirect_request(req, fp, code, msg, headers, newurl)
        if new is not None:
            # An error names the url the fetch started from, not the hop it reached.
            origin = getattr(req, "origin_url", req.full_url)
            new.origin_url = origin  # ty: ignore[unresolved-attribute]
            # urllib's own limits, checked here because it would raise with fp closed
            visited = getattr(req, "redirect_dict", {})
            if visited.get(newurl, 0) >= self.max_repeats or len(visited) >= self.max_redirections:
                raise ServiceError(f"{origin} redirects too many times")
            fp.close()  # unread: urllib would read all of its body, however large
            if (new.type, new.host) != (req.type, req.host):
                # A header input, such as an API key, is for the host it was sent to.
                new.headers = {
                    k: v for k, v in new.headers.items() if k in ("User-agent", "Accept")
                }
        return new


_local = threading.local()


class _Stop:
    """Stops the requests of one awaited call when the call is cancelled: a thread
    cannot be cancelled, but its sockets can be shut."""

    def __init__(self) -> None:
        self.stopped = False
        self.deadline: Optional[_Deadline] = None

    def stop(self) -> None:
        self.stopped = True
        if self.deadline is not None:
            self.deadline.shut()


async def _threaded(work, *args):
    """``work(*args)`` in a thread, its requests stopped when the await is cancelled."""
    stop = _Stop()

    def run():
        _local.stop = stop
        try:
            return work(*args)
        finally:
            _local.stop = None

    try:
        return await asyncio.to_thread(run)
    except asyncio.CancelledError:
        stop.stop()
        raise


class _Deadline:
    """Shuts a request's sockets when its time is up: a socket's timeout bounds
    each read, and a host that trickles bytes would never trip it."""

    def __init__(self, seconds: float):
        self.sockets: list[socket.socket] = []
        self.passed = False
        self._end = time.monotonic() + seconds
        self._timer = threading.Timer(seconds, self.shut)
        self._timer.daemon = True

    def left(self) -> float:
        return 0.0 if self.passed else max(0.0, self._end - time.monotonic())

    def watch(self, sock: socket.socket) -> None:
        # A duplicate: wrapping a socket in TLS detaches it, and shutting one shuts both.
        self.sockets.append(sock.dup())
        if self.passed:
            self.shut()

    def lift(self) -> None:
        """No end for the rest: a body written as it arrives may take as long as it
        keeps arriving, each read still waiting at most the timeout."""
        self._timer.cancel()

    def shut(self) -> None:
        self.passed = True
        for sock in self.sockets:
            with contextlib.suppress(OSError):
                sock.shutdown(socket.SHUT_RDWR)

    def __enter__(self) -> _Deadline:
        _local.deadline = self
        stop = getattr(_local, "stop", None)
        if stop is not None:
            stop.deadline = self
            if stop.stopped:
                self.passed = True
        self._timer.start()
        return self

    def __exit__(self, *exc: Any) -> None:
        self._timer.cancel()
        _local.deadline = None
        for sock in self.sockets:
            sock.close()


class _Connection(http.client.HTTPConnection):
    """Watched by its request's deadline, which also bounds connecting, and refusing
    to talk to a private address, whatever name resolved to it, unless the chain is
    a localnet on this machine, and to any but this machine as ``localhost``, which
    a document read by its url is trusted for."""

    def __init__(self, *args, public: bool, **kwargs):
        super().__init__(*args, **kwargs)
        self.public = public
        self._create_connection = self._connect

    def _connect(self, address, timeout=None, *args, **kwargs):
        deadline = _local.deadline
        timeout = timeout if isinstance(timeout, (int, float)) else None
        host, port = address
        error: Exception = OSError(f"{host} has no address")
        for family, kind, proto, _, peer in _lookup(host, port, deadline):
            if self.public and not _is_global(peer[0]):
                error = ServiceError(f"{self.host} is not a public host")
                continue
            if self.host.lower() == "localhost" and not _is_loopback(peer[0]):
                error = ServiceError(f"{self.host} is not this machine")
                continue
            left = deadline.left()
            if left <= 0:
                raise TimeoutError(f"connecting to {host} took too long")
            sock = socket.socket(family, kind, proto)
            deadline.watch(sock)
            try:
                sock.settimeout(min(left, timeout) if timeout else left)
                sock.connect(peer)
            except OSError as failed:
                sock.close()
                error = failed
                continue
            sock.settimeout(timeout)
            return sock
        raise error


# A lookup past its deadline keeps its thread until the system resolver gives up. This
# bounds how many can pile up; it is well above the 8 lookups `discover` runs at once,
# so a few stalled hosts do not hold up the others.
_resolver_slots = threading.BoundedSemaphore(64)


def _lookup(host: str, port: Any, deadline: _Deadline) -> list:
    """The addresses of ``host``, looked up within the deadline: the lookup itself
    cannot be stopped, so it runs on in its own thread when time is up."""
    found: list = []

    def look_up() -> None:
        try:
            found.append(socket.getaddrinfo(host, port, 0, socket.SOCK_STREAM))
        except OSError as error:
            found.append(error)
        finally:
            _resolver_slots.release()

    worker = threading.Thread(target=look_up, daemon=True)
    while not _resolver_slots.acquire(timeout=min(deadline.left(), 0.05)):
        if deadline.left() <= 0:
            raise TimeoutError(f"looking up {host} took too long")
    try:
        worker.start()
    except RuntimeError:
        _resolver_slots.release()
        raise
    while worker.is_alive() and deadline.left() > 0:
        worker.join(min(deadline.left(), 0.05))
    if not found:
        raise TimeoutError(f"looking up {host} took too long")
    if isinstance(found[0], OSError):
        raise found[0]
    return found[0]


_NAT64 = ipaddress.ip_network("64:ff9b::/96")


def _is_global(address: Any) -> bool:
    """Whether an address is a public one, as is the IPv4 address an IPv6 one stands for."""
    ip = ipaddress.ip_address(str(address).split("%")[0])
    if ip.version == 6:
        if ip.ipv4_mapped is not None:
            ip = ip.ipv4_mapped
        elif ip in _NAT64:
            ip = ipaddress.ip_address(int(ip) & 0xFFFFFFFF)
    # Python counts the site-local addresses, fec0::/10, as global.
    return (
        ip.is_global
        and not ip.is_multicast
        and not ip.is_reserved
        and not (ip.version == 6 and ip.is_site_local)
    )


class _TLSConnection(_Connection, http.client.HTTPSConnection):
    pass


class _HTTP(urllib.request.HTTPHandler):
    def __init__(self, local: bool):
        super().__init__()
        self._local = local

    def http_open(self, req):
        return self.do_open(_Connection, req, public=not self._local)


class _HTTPS(urllib.request.HTTPSHandler):
    def __init__(self, local: bool):
        self._tls = ssl.create_default_context()
        super().__init__(context=self._tls)
        self._local = local

    def https_open(self, req):
        return self.do_open(_TLSConnection, req, context=self._tls, public=not self._local)


@functools.lru_cache(maxsize=2)
def _opener(local: bool) -> urllib.request.OpenerDirector:
    # Only http and https. build_opener would also add file://, ftp:// and data:
    # handlers, so any url that slipped past the scheme check could read a local
    # file. Connect to the address we checked; a proxy would resolve the name again.
    director = urllib.request.OpenerDirector()
    for handler in (
        urllib.request.ProxyHandler({}),
        urllib.request.UnknownHandler(),
        _Redirects(local),
        _HTTP(local),
        _HTTPS(local),
        urllib.request.HTTPErrorProcessor(),
        urllib.request.HTTPDefaultErrorHandler(),
    ):
        director.add_handler(handler)
    return director


def _check_timeout(timeout: float) -> None:
    if type(timeout) not in (int, float) or not 0 < timeout < threading.TIMEOUT_MAX:
        raise ServiceError(
            f"timeout must be positive and below {threading.TIMEOUT_MAX:g} seconds",
            code="invalid_argument",
        )


def _send(
    method: str,
    url: str,
    headers: Mapping[str, str],
    data: bytes,
    local: bool = False,
    limit: int = MAX_RESPONSE_BYTES,
    timeout: float = TIMEOUT,
    into: Optional[Callable[[Response], Optional[IO[bytes]]]] = None,
) -> Response:
    _check_timeout(timeout)
    request = urllib.request.Request(url, data=data or None, headers=dict(headers), method=method)
    with _Deadline(timeout) as deadline:
        try:
            try:
                reply = _opener(local).open(request, timeout=timeout)
            except urllib.error.HTTPError as error:
                reply = error
            with reply:
                status = reply.getcode() or 0
                fields = _headers(reply.headers)
                body = b""
                if method != "HEAD" and status not in (204, 304):
                    head = Response(status, fields, b"", reply.geturl())
                    try:
                        sink = into(head) if into is not None and head.ok else None
                    except OSError as error:
                        raise ServiceError(
                            f"cannot write the response from {url}: {error}",
                            status=status,
                            code="output",
                        ) from None
                    if sink is None:
                        body = _read(reply, limit, url, fields)
                    else:
                        deadline.lift()
                        _stream(reply, sink, url, fields)
                response = Response(status, fields, body, reply.geturl())
            if deadline.passed:  # a body that ends with the connection may be cut off
                raise ServiceError(f"{url} did not answer within {timeout:g} s", code="timeout")
            return response
        except (
            ServiceError,
            urllib.error.URLError,
            http.client.HTTPException,
            OSError,
            ValueError,
        ) as error:
            reason = getattr(error, "reason", None) or error
            if deadline.passed or isinstance(reason, TimeoutError):
                raise ServiceError(
                    f"{url} did not answer within {timeout:g} s", code="timeout"
                ) from None
            if isinstance(error, ServiceError):
                raise
            raise ServiceError(f"could not reach {url}: {reason}", code="unreachable") from None


def _fetch(
    url: str,
    what: str,
    local: bool = False,
    timeout: float = FETCH_TIMEOUT,
    limit: Optional[int] = None,
) -> Response:
    """What ``url`` answers a GET for JSON: a document, or a spec, which has what the
    specs before it left as its ``limit`` and may be YAML."""
    checked = _checked_url(url, what, local)
    accept = _JSON if limit is None else f"{_JSON}, application/yaml;q=0.9, text/yaml;q=0.9"
    headers = {"User-Agent": _USER_AGENT, "Accept": accept}
    try:
        return _send("GET", checked, headers, b"", local, limit or MAX_DOCUMENT_BYTES, timeout)
    except ServiceError as error:
        if error.code != "limit_exceeded" or limit is None:
            raise
        raise ServiceError(
            f"{what} at {url} takes the specs past {MAX_SPEC_BYTES >> 20} MiB in all",
            code="limit_exceeded",
        ) from None


def _json_object(
    response: Response, url: str, what: str, yaml_nodes: Optional[list[int]] = None
) -> dict:
    """A response as the JSON object it is, or, for a spec, the YAML one."""
    if not response.ok:
        message = response.message[:200]
        raise ServiceError(
            f"{what} at {url} answered HTTP {response.status}"
            + (f": {message}" if message else ""),
            status=response.status,
            code="http",
        )
    try:
        value = response.json()
    except RecursionError:
        raise ServiceError(f"{what} at {url} is nested too deeply", code="limit_exceeded") from None
    except ValueError:
        if yaml_nodes is None:
            raise ServiceError(f"{what} at {url} is not JSON") from None
        if len(response.content) > MAX_YAML_BYTES:
            raise ServiceError(
                f"{what} at {url} is not JSON, and YAML is read up to {MAX_YAML_BYTES >> 20} MiB",
                code="limit_exceeded",
            ) from None
        value = _yaml(response.content.decode("utf-8", "replace"), url, what, yaml_nodes)
    if not isinstance(value, dict):
        raise ServiceError(f"{what} at {url} is not a JSON object")
    return value


def _yaml(text: str, url: str, what: str, nodes: list[int]) -> Any:
    """The YAML at ``url`` as JSON would read it: scalar keys become text, as an
    unquoted status code ``200:`` is, and values JSON has no type for are refused.
    What it reads, whether or not it is YAML in the end, is taken from ``nodes[0]``."""
    import yaml

    # The pure Python parser takes time quadratic in nesting depth, so a few
    # kilobytes of brackets would hold it for minutes; libyaml does not.
    if not yaml.__with_libyaml__:
        raise ServiceError(
            f"{what} at {url} is YAML, which needs PyYAML built with libyaml: reinstall "
            "PyYAML from its wheel, or ask the publisher to serve JSON"
        )
    loader = _yaml_loader()
    limit, count = nodes[0], 0
    # Charge an alias the cost of its anchor without walking that tree again.
    # Only completed anchors can be used, so recursive values fail here.
    anchors: dict[str, int] = {}
    containers: list[tuple[Optional[str], int]] = [(None, 0)]
    try:
        for count, event in enumerate(yaml.parse(text, Loader=loader), 1):
            if count > limit:
                raise ServiceError(
                    f"the OpenAPI specs at {url} have too many entries", code="limit_exceeded"
                )
            if isinstance(event, yaml.CollectionStartEvent):
                if len(containers) >= MAX_YAML_DEPTH:
                    raise ServiceError(
                        f"{what} at {url} is nested too deeply", code="limit_exceeded"
                    )
                if event.anchor is not None:
                    anchors.pop(event.anchor, None)
                containers.append((event.anchor, 1))
                continue
            if isinstance(event, yaml.CollectionEndEvent):
                anchor, cost = containers.pop()
            elif isinstance(event, yaml.ScalarEvent):
                anchor, cost = event.anchor, _node_cost(event.value)
            elif isinstance(event, yaml.AliasEvent):
                if event.anchor not in anchors:
                    if any(anchor == event.anchor for anchor, _ in containers):
                        raise ServiceError(
                            f"{what} at {url} has a recursive YAML alias", code="limit_exceeded"
                        )
                    raise ServiceError(f"{what} at {url} has an undefined YAML alias")
                anchor, cost = None, anchors[event.anchor]
            else:
                continue
            if anchor is not None:
                anchors[anchor] = cost
            parent, size = containers[-1]
            if size + cost > limit:
                raise ServiceError(
                    f"{what} at {url} expands into too many entries", code="limit_exceeded"
                )
            containers[-1] = (parent, size + cost)
        try:
            value = yaml.load(text, Loader=loader)
        except (KeyError, IndexError, AttributeError, TypeError, OverflowError) as error:
            # PyYAML's constructors raise these, not its own error, for a value that
            # does not fit the tag it is given, as `!!bool maybe`.
            raise yaml.YAMLError(error) from None
    except (yaml.YAMLError, RecursionError, ValueError):
        raise ServiceError(f"{what} at {url} is neither JSON nor YAML") from None
    finally:
        nodes[0] -= max(count, containers[0][1])
    pending = [value]
    while pending:
        node = pending.pop()
        if isinstance(node, dict):
            if not all(isinstance(key, str) for key in node):
                items = list(node.items())
                node.clear()
                node.update((_yaml_key(key, url, what), item) for key, item in items)
                if len(node) != len(items):
                    raise ServiceError(f"{what} at {url} has two keys that read as one text")
            pending.extend(node.values())
        elif isinstance(node, list):
            pending.extend(node)
        elif isinstance(node, float) and not math.isfinite(node):
            raise ServiceError(f"{what} at {url} holds {node}, which JSON cannot")
        elif not isinstance(node, (str, int, float, type(None))):
            raise ServiceError(f"{what} at {url} holds a {type(node).__name__}, which JSON cannot")
    return value


def _yaml_key(key: object, url: str, what: str) -> str:
    if isinstance(key, str):
        return key
    if isinstance(key, int) or (isinstance(key, float) and math.isfinite(key)) or key is None:
        return json.dumps(key)
    raise ServiceError(f"{what} at {url} has a {type(key).__name__} key, which JSON cannot")


@functools.cache
def _yaml_loader() -> type:
    """A safe YAML loader of the 1.2 core schema, as OpenAPI is written: a date stays
    text, and so do ``on``, ``yes``, ``no``, ``1:20`` and ``=``, ``012`` is 12 and
    ``1e3`` is 1000.0, where YAML 1.1 reads them otherwise."""
    import yaml

    base = yaml.CSafeLoader
    replaced = {
        "tag:yaml.org,2002:timestamp",
        "tag:yaml.org,2002:bool",
        "tag:yaml.org,2002:int",
        "tag:yaml.org,2002:float",
        "tag:yaml.org,2002:value",
    }
    loader = type("OpenAPILoader", (base,), {})
    loader.yaml_implicit_resolvers = {
        first: [(tag, pattern) for tag, pattern in resolvers if tag not in replaced]
        for first, resolvers in base.yaml_implicit_resolvers.items()
    }
    loader.add_implicit_resolver(
        "tag:yaml.org,2002:bool",
        re.compile(r"^(?:true|True|TRUE|false|False|FALSE)$"),
        list("tTfF"),
    )
    loader.add_implicit_resolver(
        "tag:yaml.org,2002:int",
        re.compile(r"^(?:[-+]?[0-9]+|0o[0-7]+|0x[0-9a-fA-F]+)$"),
        list("-+0123456789"),
    )
    loader.add_implicit_resolver(
        "tag:yaml.org,2002:float",
        re.compile(
            r"^(?:[-+]?(?:\.[0-9]+|[0-9]+(?:\.[0-9]*)?)(?:[eE][-+]?[0-9]+)?"
            r"|[-+]?\.(?:inf|Inf|INF)|\.(?:nan|NaN|NAN))$"
        ),
        list("-+.0123456789"),
    )

    def integer(loader, node) -> int:
        text = loader.construct_scalar(node)
        value = int(text, {"0x": 16, "0o": 8}.get(text[:2], 10))
        str(value)  # int() bounds the length of a decimal only, and JSON writes one
        return value

    def flatten_mapping(loader, node) -> None:
        # PyYAML's own takes each merge key out of the mapping's list, which is time by
        # the square of how many a mapping has. This reads the list once.
        merged, own = [], []
        for key, value in node.value:
            if key.tag != "tag:yaml.org,2002:merge":
                own.append((key, value))
                continue
            for part in reversed(value.value) if isinstance(value, yaml.SequenceNode) else [value]:
                if not isinstance(part, yaml.MappingNode):
                    raise yaml.constructor.ConstructorError(
                        None, None, "expected a mapping to merge", part.start_mark
                    )
                loader.flatten_mapping(part)
                merged.extend(part.value)
        node.value = merged + own

    loader.add_constructor("tag:yaml.org,2002:int", integer)
    loader.flatten_mapping = flatten_mapping
    return loader


def _headers(headers) -> dict[str, str]:
    fields = {key.lower(): value for key, value in (headers.items() if headers else [])}
    if "content-length" in fields:  # every one sent, so that a repeated length is refused
        fields["content-length"] = ",".join(headers.get_all("content-length"))
    return fields


def _length(headers: Mapping[str, str], url: str) -> Optional[str]:
    """The length a response says its body has, as its digits; None when it says none."""
    raw = headers.get("content-length")
    if raw is None:
        return None
    if "transfer-encoding" in headers or not re.fullmatch(r"[0-9]+", raw):
        raise ServiceError(f"the response from {url} has an invalid Content-Length")
    return raw.lstrip("0") or "0"


def _stream(reply, sink: IO[bytes], url: str, headers: Mapping[str, str]) -> None:
    """Write a body to ``sink`` as it arrives, checking it is as long as it said."""
    expected = _length(headers, url)
    read = getattr(reply, "read1", reply.read)
    status = getattr(reply, "status", None)
    written = 0
    while chunk := read(1 << 16):
        try:
            rest = chunk
            while rest:
                count = sink.write(rest)
                if count is None:  # a sink that does not count takes it all
                    break
                if count <= 0:
                    raise OSError("the output took nothing")
                rest = rest[count:]
            sink.flush()
        except OSError as error:
            raise ServiceError(
                f"cannot write the response from {url}: {error}", status=status, code="output"
            ) from None
        written += len(chunk)
    if expected is not None and str(written) != expected:
        raise ServiceError(
            f"the response from {url} ended early", status=status, code="unreachable"
        )


def _read(reply, limit: int, url: str, headers: Mapping[str, str]) -> bytes:
    expected = _length(headers, url)
    # By its digits first: a length can be too long to be a number.
    if expected is not None and (len(expected) > len(str(limit)) or int(expected) > limit):
        raise ServiceError(
            f"the response from {url} is over {limit >> 20} MiB", code="limit_exceeded"
        )
    content = reply.read(limit + 1)
    if len(content) > limit:
        raise ServiceError(
            f"the response from {url} is over {limit >> 20} MiB", code="limit_exceeded"
        )
    if expected is not None and str(len(content)) != expected:
        raise ServiceError(
            f"the response from {url} ended early",
            status=getattr(reply, "status", None),
            code="unreachable",
        )
    return content
