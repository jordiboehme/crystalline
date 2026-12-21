"""The Helm chart (design D10, D13): rendered with `helm template` and read back as objects.

Skipped when `helm` is not installed, except in CI, where a missing `helm` fails the run.
"""

import copy
import os
import shutil
import subprocess
import sys
import time
from pathlib import Path
from typing import Any

import pytest
import yaml

CHART = Path(__file__).resolve().parent.parent / "chart"
HELM = shutil.which("helm")

if HELM is None:
    if os.environ.get("CI"):
        raise RuntimeError("helm is required in CI for the chart tests")
    pytest.skip("helm is not installed", allow_module_level=True)

REGION = "eu-central-1"
BEDROCK_CIDRS = ["10.0.10.0/28", "10.0.11.0/28"]
STS_CIDRS = ["10.0.12.0/28"]
CRYSTALLINE_PORT = 8080
CRYSTALLINE_PODS = {"app.kubernetes.io/name": "crystalline"}
CRYSTALLINE_NAMESPACE = {"kubernetes.io/metadata.name": "knowledge"}
SECRET_DIR = "/var/run/secrets/reverie"

BASE: dict[str, Any] = {
    "env": {
        "CRYSTALLINE_REMOTE_URL": "http://crystalline.knowledge.svc:8080",
        "AWS_REGION": REGION,
        "REVERIE_MODEL_ID": "eu.anthropic.claude-sonnet-5-5",
    },
    "secrets": {"remoteToken": {"name": "reverie-tokens", "key": "agent"}},
    "network": {
        "crystalline": {
            "podSelector": CRYSTALLINE_PODS,
            "namespaceSelector": CRYSTALLINE_NAMESPACE,
            "port": CRYSTALLINE_PORT,
        },
        "bedrock": {"endpointCidrs": BEDROCK_CIDRS},
        # IRSA's credential route: the STS VPC endpoint.
        "sts": {"endpointCidrs": STS_CIDRS},
    },
}

DNS_RULE: dict[str, Any] = {
    "to": [
        {
            "namespaceSelector": {
                "matchLabels": {"kubernetes.io/metadata.name": "kube-system"}
            },
            "podSelector": {"matchLabels": {"k8s-app": "kube-dns"}},
        }
    ],
    "ports": [{"protocol": "UDP", "port": 53}, {"protocol": "TCP", "port": 53}],
}
CRYSTALLINE_RULE: dict[str, Any] = {
    "to": [
        {
            "namespaceSelector": {"matchLabels": CRYSTALLINE_NAMESPACE},
            "podSelector": {"matchLabels": CRYSTALLINE_PODS},
        }
    ],
    "ports": [{"protocol": "TCP", "port": CRYSTALLINE_PORT}],
}


def https_rule(cidrs: list[str]) -> dict[str, Any]:
    return {
        "to": [{"ipBlock": {"cidr": c}} for c in cidrs],
        "ports": [{"protocol": "TCP", "port": 443}],
    }


POD_IDENTITY_RULE: dict[str, Any] = {
    "to": [{"ipBlock": {"cidr": "169.254.170.23/32"}}],
    "ports": [{"protocol": "TCP", "port": 80}],
}


def values(**changes: Any) -> dict[str, Any]:
    """BASE with dotted keys set; a value of None removes the key."""
    out = copy.deepcopy(BASE)
    for dotted, value in changes.items():
        *path, last = dotted.split("__")
        node = out
        for part in path:
            node = node.setdefault(part, {})
        if value is None:
            node.pop(last, None)
        else:
            node[last] = value
    return out


def helm_template(
    vals: dict[str, Any], tmp_path: Path
) -> subprocess.CompletedProcess[str]:
    file = tmp_path / "values.yaml"
    file.write_text(yaml.safe_dump(vals))
    assert HELM is not None
    return subprocess.run(
        [HELM, "template", "reverie", str(CHART), "-f", str(file)],
        capture_output=True,
        text=True,
        check=False,
    )


def render(vals: dict[str, Any], tmp_path: Path) -> list[dict[str, Any]]:
    done = helm_template(vals, tmp_path)
    assert done.returncode == 0, done.stderr
    return [d for d in yaml.safe_load_all(done.stdout) if d]


def render_error(vals: dict[str, Any], tmp_path: Path) -> str:
    done = helm_template(vals, tmp_path)
    assert done.returncode != 0, "rendering should have failed"
    return done.stderr


def one(docs: list[dict[str, Any]], kind: str) -> dict[str, Any]:
    (doc,) = [d for d in docs if d["kind"] == kind]
    return doc


def container(docs: list[dict[str, Any]]) -> dict[str, Any]:
    (c,) = one(docs, "Deployment")["spec"]["template"]["spec"]["containers"]
    return c


def env_of(docs: list[dict[str, Any]]) -> dict[str, dict[str, Any]]:
    return {e["name"]: e for e in container(docs)["env"]}


# --- No egress peer has a default -----------------------------------------------------------


@pytest.mark.parametrize(
    ("change", "named"),
    [
        ({"network__crystalline": None}, "network.crystalline"),
        (
            {"network__crystalline": {"port": CRYSTALLINE_PORT}},
            "network.crystalline",
        ),
        ({"network__crystalline__port": None}, "network.crystalline.port"),
        ({"network__bedrock": None}, "network.bedrock.endpointCidrs"),
        ({"network__bedrock__endpointCidrs": []}, "network.bedrock.endpointCidrs"),
    ],
)
def test_render_fails_without_egress_peers(
    change: dict[str, Any], named: str, tmp_path: Path
) -> None:
    assert named in render_error(values(**change), tmp_path)


# --- What the AWS credentials need (unless a Bedrock API key is given) -----------------------

NO_ROUTE: dict[str, Any] = {"network__sts": None}
ROLE_ARN = "arn:aws:iam::123456789012:role/reverie"


def test_render_fails_without_a_credential_route(tmp_path: Path) -> None:
    err = render_error(values(**NO_ROUTE), tmp_path)
    for key in (
        "secrets.bedrockApiKey",
        "network.podIdentity",
        "network.sts.endpointCidrs",
        "network.cilium.enabled",
    ):
        assert key in err


@pytest.mark.parametrize(
    "route",
    [
        {"secrets__bedrockApiKey": {"name": "bedrock", "key": "k"}},
        {"network__podIdentity": True},
        {"network__sts": {"endpointCidrs": STS_CIDRS}},
        {"network__cilium": {"enabled": True}},
    ],
)
def test_each_credential_route_renders(route: dict[str, Any], tmp_path: Path) -> None:
    render(values(**{**NO_ROUTE, **route}), tmp_path)


def test_irsa_needs_sts_even_with_pod_identity(tmp_path: Path) -> None:
    # The AWS SDK tries web identity (IRSA) before the Pod Identity agent, so an IRSA
    # annotation needs STS whatever else is open.
    vals = values(
        **NO_ROUTE,
        network__podIdentity=True,
        serviceAccount={"annotations": {"eks.amazonaws.com/role-arn": ROLE_ARN}},
    )
    err = render_error(vals, tmp_path)
    assert "eks.amazonaws.com/role-arn" in err and "network.sts.endpointCidrs" in err
    vals["network"]["cilium"] = {"enabled": True}  # STS by host name
    render(vals, tmp_path)
    del vals["network"]["cilium"]
    vals["secrets"]["bedrockApiKey"] = {
        "name": "bedrock",
        "key": "k",
    }  # no AWS role used
    render(vals, tmp_path)


def test_a_namespace_selector_needs_a_pod_selector(tmp_path: Path) -> None:
    vals = values(
        network__crystalline={
            "cidrs": ["10.1.0.0/24"],
            "namespaceSelector": CRYSTALLINE_NAMESPACE,
            "port": CRYSTALLINE_PORT,
        }
    )
    assert "network.crystalline.namespaceSelector" in render_error(vals, tmp_path)


@pytest.mark.parametrize("block", ["secrets", "network__dns"])
def test_a_nulled_block_fails_with_the_charts_message(
    block: str, tmp_path: Path
) -> None:
    # null (not absent) removes the chart's default block too.
    vals = values()
    *path, last = block.split("__")
    node = vals
    for part in path:
        node = node[part]
    node[last] = None
    err = render_error(vals, tmp_path)
    assert "nil pointer" not in err
    assert block.replace("__", ".") in err


def test_render_fails_with_the_chart_defaults(tmp_path: Path) -> None:
    # An install with no values at all neither opens nor blocks a path quietly.
    assert "network.crystalline" in render_error({}, tmp_path)


@pytest.mark.parametrize("name", ["CRYSTALLINE_REMOTE_URL", "AWS_REGION"])
def test_render_fails_without_a_required_setting(name: str, tmp_path: Path) -> None:
    assert f"env.{name}" in render_error(values(**{f"env__{name}": ""}), tmp_path)


def test_a_missing_service_account_name_is_listed_with_the_other_errors(
    tmp_path: Path,
) -> None:
    # One render names every problem, this one included.
    err = render_error(
        values(serviceAccount__create=False, env__AWS_REGION=""), tmp_path
    )
    assert "serviceAccount.name is required" in err
    assert "env.AWS_REGION" in err


def test_render_fails_without_a_model_id(tmp_path: Path) -> None:
    assert "REVERIE_MODEL_ID" in render_error(
        values(env__REVERIE_MODEL_ID=None), tmp_path
    )


def test_each_enabled_loop_needs_a_model_id(tmp_path: Path) -> None:
    # Reflect is on by default: an evolve model alone leaves it without one.
    vals = values(
        env__REVERIE_MODEL_ID=None,
        env__REVERIE_EVOLVE_MODEL_ID="eu.anthropic.claude-sonnet-5-5",
        env__REVERIE_EVOLVE_SCHEDULE="0 3 * * *",
    )
    err = render_error(vals, tmp_path)
    assert "REVERIE_REFLECT_MODEL_ID" in err
    assert "REVERIE_EVOLVE_MODEL_ID" not in err
    vals["env"]["REVERIE_REFLECT_SCHEDULE"] = ""  # evolve only
    render(vals, tmp_path)


def test_a_per_loop_model_id_is_enough(tmp_path: Path) -> None:
    docs = render(
        values(
            env__REVERIE_MODEL_ID=None,
            env__REVERIE_REFLECT_MODEL_ID="eu.anthropic.claude-haiku-5-5",
        ),
        tmp_path,
    )
    assert env_of(docs)["REVERIE_REFLECT_MODEL_ID"]["value"] == (
        "eu.anthropic.claude-haiku-5-5"
    )
    # The shared id's default is null, so no empty variable is rendered for it.
    assert "REVERIE_MODEL_ID" not in env_of(docs)


# --- The network policies --------------------------------------------------------------------


def test_ingress_denied(tmp_path: Path) -> None:
    docs = render(BASE, tmp_path)
    policy = one(docs, "NetworkPolicy")
    assert policy["spec"]["policyTypes"] == ["Ingress", "Egress"]
    assert "ingress" not in policy["spec"]
    labels = one(docs, "Deployment")["spec"]["template"]["metadata"]["labels"]
    selector = policy["spec"]["podSelector"]["matchLabels"]
    assert selector.items() <= labels.items()


def test_egress_peers_exact(tmp_path: Path) -> None:
    policy = one(
        render(values(network__sts={"endpointCidrs": STS_CIDRS}), tmp_path),
        "NetworkPolicy",
    )
    assert policy["spec"]["egress"] == [
        DNS_RULE,
        CRYSTALLINE_RULE,
        https_rule(BEDROCK_CIDRS),
        https_rule(STS_CIDRS),
    ]


def test_egress_without_sts_has_no_sts_rule(tmp_path: Path) -> None:
    # A Bedrock API key needs no STS; IRSA adds its endpoint's CIDRs.
    vals = values(
        network__sts=None, secrets__bedrockApiKey={"name": "bedrock", "key": "k"}
    )
    policy = one(render(vals, tmp_path), "NetworkPolicy")
    assert policy["spec"]["egress"] == [
        DNS_RULE,
        CRYSTALLINE_RULE,
        https_rule(BEDROCK_CIDRS),
    ]


def test_pod_identity_adds_its_agent(tmp_path: Path) -> None:
    vals = values(network__sts=None, network__podIdentity=True)
    policy = one(render(vals, tmp_path), "NetworkPolicy")
    assert policy["spec"]["egress"] == [
        DNS_RULE,
        CRYSTALLINE_RULE,
        https_rule(BEDROCK_CIDRS),
        POD_IDENTITY_RULE,
    ]


def test_crystalline_by_cidrs(tmp_path: Path) -> None:
    vals = values(
        network__crystalline={"cidrs": ["10.1.0.0/24"], "port": CRYSTALLINE_PORT}
    )
    policy = one(render(vals, tmp_path), "NetworkPolicy")
    assert policy["spec"]["egress"][1] == {
        "to": [{"ipBlock": {"cidr": "10.1.0.0/24"}}],
        "ports": [{"protocol": "TCP", "port": CRYSTALLINE_PORT}],
    }


def test_crystalline_pods_in_the_own_namespace(tmp_path: Path) -> None:
    vals = values(
        network__crystalline={"podSelector": CRYSTALLINE_PODS, "port": CRYSTALLINE_PORT}
    )
    policy = one(render(vals, tmp_path), "NetworkPolicy")
    assert policy["spec"]["egress"][1]["to"] == [
        {"podSelector": {"matchLabels": CRYSTALLINE_PODS}}
    ]


def test_no_cilium_policy_by_default(tmp_path: Path) -> None:
    kinds = [d["kind"] for d in render(BASE, tmp_path)]
    assert "CiliumNetworkPolicy" not in kinds


def test_cilium_option(tmp_path: Path) -> None:
    vals = values(
        network__bedrock=None, network__sts=None, network__cilium={"enabled": True}
    )
    docs = render(vals, tmp_path)  # satisfies the Bedrock route requirement
    cnp = one(docs, "CiliumNetworkPolicy")
    spec = cnp["spec"]
    assert (
        spec["endpointSelector"]["matchLabels"]
        == (one(docs, "NetworkPolicy")["spec"]["podSelector"]["matchLabels"])
    )
    assert spec["egress"] == [
        {
            # toFQDNs learns addresses only from DNS answers its proxy saw.
            "toEndpoints": [
                {
                    "matchLabels": {
                        "k8s:io.kubernetes.pod.namespace": "kube-system",
                        "k8s:k8s-app": "kube-dns",
                    }
                }
            ],
            "toPorts": [
                {
                    "ports": [
                        {"port": "53", "protocol": "UDP"},
                        {"port": "53", "protocol": "TCP"},
                    ],
                    "rules": {"dns": [{"matchPattern": "*"}]},
                }
            ],
        },
        {
            "toFQDNs": [
                {"matchName": f"bedrock-runtime.{REGION}.amazonaws.com"},
                {"matchName": f"sts.{REGION}.amazonaws.com"},
            ],
            "toPorts": [{"ports": [{"port": "443", "protocol": "TCP"}]}],
        },
    ]
    assert "ingress" not in spec and "ingressDeny" not in spec
    # Without endpoint CIDRs the NetworkPolicy keeps DNS and Crystalline only.
    assert one(docs, "NetworkPolicy")["spec"]["egress"] == [DNS_RULE, CRYSTALLINE_RULE]


def test_dns_cidrs_add_a_node_local_dns_cache(tmp_path: Path) -> None:
    # NodeLocal DNSCache answers on a link-local address, not from the kube-dns pods.
    vals = values(network__dns__cidrs=["169.254.20.10/32"])
    docs = render(vals, tmp_path)
    dns = one(docs, "NetworkPolicy")["spec"]["egress"][0]
    assert dns["to"] == [
        *DNS_RULE["to"],
        {"ipBlock": {"cidr": "169.254.20.10/32"}},
    ]
    assert dns["ports"] == DNS_RULE["ports"]


def test_dns_cidrs_reach_the_cilium_dns_rule(tmp_path: Path) -> None:
    vals = values(
        network__bedrock=None,
        network__sts=None,
        network__cilium={"enabled": True},
        network__dns__cidrs=["169.254.20.10/32"],
    )
    egress = one(render(vals, tmp_path), "CiliumNetworkPolicy")["spec"]["egress"]
    to_dns = egress[0]["toPorts"]
    assert egress[1] == {"toCIDR": ["169.254.20.10/32"], "toPorts": to_dns}
    assert "toFQDNs" in egress[2]


# --- Secrets by reference only ---------------------------------------------------------------

TOKEN_VARS = {
    "CRYSTALLINE_REMOTE_TOKEN",
    "CRYSTALLINE_REMOTE_TOKEN_FILE",
    "REVERIE_REFLECT_TOKEN",
    "REVERIE_REFLECT_TOKEN_FILE",
    "REVERIE_EVOLVE_TOKEN",
    "REVERIE_EVOLVE_TOKEN_FILE",
    "AWS_BEARER_TOKEN_BEDROCK",
}


def secret_volumes(docs: list[dict[str, Any]]) -> dict[str, dict[str, Any]]:
    pod = one(docs, "Deployment")["spec"]["template"]["spec"]
    return {v["name"]: v["secret"] for v in pod["volumes"] if "secret" in v}


def test_secrets_by_reference_only(tmp_path: Path) -> None:
    vals = values(
        secrets={
            "remoteToken": {"name": "tokens", "key": "shared"},
            "reflectToken": {"name": "tokens", "key": "reflect"},
            "evolveToken": {"name": "evolve-token", "key": "token"},
            "bedrockApiKey": {"name": "bedrock", "key": "api-key"},
        }
    )
    docs = render(vals, tmp_path)
    assert "Secret" not in [d["kind"] for d in docs]
    env = env_of(docs)
    # The agent tokens are files from Secret volumes; the Bedrock key is a secretKeyRef,
    # because botocore reads it from the environment only.
    assert env["AWS_BEARER_TOKEN_BEDROCK"]["valueFrom"] == {
        "secretKeyRef": {"name": "bedrock", "key": "api-key"}
    }
    volumes = secret_volumes(docs)
    mounts = {
        m["mountPath"]: m for m in container(docs)["volumeMounts"] if m.get("readOnly")
    }
    for var, secret, key in [
        ("CRYSTALLINE_REMOTE_TOKEN_FILE", "tokens", "shared"),
        ("REVERIE_REFLECT_TOKEN_FILE", "tokens", "reflect"),
        ("REVERIE_EVOLVE_TOKEN_FILE", "evolve-token", "token"),
    ]:
        path = Path(env[var]["value"])
        mount = mounts[str(path.parent)]
        volume = volumes[mount["name"]]
        assert volume["secretName"] == secret
        assert volume["items"] == [{"key": key, "path": path.name}]
        # The process runs as 65532; fsGroup makes the file readable by its group.
        assert volume["defaultMode"] == 0o440
    # No token variable carries a literal value, and no plain token variable is set at all.
    for name in TOKEN_VARS & env.keys():
        assert name.endswith("_FILE") or "valueFrom" in env[name]
        assert name.endswith("_FILE") or "value" not in env[name]
    assert {"CRYSTALLINE_REMOTE_TOKEN", "REVERIE_REFLECT_TOKEN"}.isdisjoint(env)
    pod = one(docs, "Deployment")["spec"]["template"]["spec"]
    assert pod["securityContext"]["fsGroup"] == 65532


def test_bedrock_key_env_only_when_given(tmp_path: Path) -> None:
    env = env_of(render(BASE, tmp_path))
    assert "AWS_BEARER_TOKEN_BEDROCK" not in env
    assert env["CRYSTALLINE_REMOTE_TOKEN_FILE"]["value"] == f"{SECRET_DIR}/remote/token"


@pytest.mark.parametrize("name", sorted(TOKEN_VARS | {"AWS_SECRET_ACCESS_KEY"}))
def test_a_token_in_env_is_refused(name: str, tmp_path: Path) -> None:
    err = render_error(values(**{f"env__{name}": "x" * 16}), tmp_path)
    assert name in err and "secrets." in err


def test_render_fails_without_any_agent_token(tmp_path: Path) -> None:
    assert "secrets.remoteToken" in render_error(values(secrets={}), tmp_path)


def test_one_token_per_enabled_loop_is_enough(tmp_path: Path) -> None:
    # Evolve is off by default, so a reflect token alone serves.
    docs = render(values(secrets={"reflectToken": {"name": "r", "key": "t"}}), tmp_path)
    assert "CRYSTALLINE_REMOTE_TOKEN_FILE" not in env_of(docs)
    # With evolve on, it needs its own token or the shared one.
    on = values(
        secrets={"reflectToken": {"name": "r", "key": "t"}},
        env__REVERIE_EVOLVE_SCHEDULE="0 3 * * *",
    )
    assert "secrets.remoteToken" in render_error(on, tmp_path)
    on["secrets"]["evolveToken"] = {"name": "e", "key": "t"}
    render(on, tmp_path)


# --- The Deployment --------------------------------------------------------------------------


def test_deployment_shape(tmp_path: Path) -> None:
    docs = render(BASE, tmp_path)
    deployment = one(docs, "Deployment")
    spec = deployment["spec"]
    pod = spec["template"]["spec"]
    c = container(docs)
    assert spec["replicas"] == 1
    assert spec["strategy"] == {"type": "Recreate"}
    assert pod["terminationGracePeriodSeconds"] == 30
    assert pod["automountServiceAccountToken"] is False
    assert pod["serviceAccountName"] == one(docs, "ServiceAccount")["metadata"]["name"]
    assert pod["securityContext"]["runAsNonRoot"] is True
    assert pod["securityContext"]["runAsUser"] == 65532
    assert pod["securityContext"]["runAsGroup"] == 65532
    assert c["securityContext"] == {
        "allowPrivilegeEscalation": False,
        "readOnlyRootFilesystem": True,
        "capabilities": {"drop": ["ALL"]},
    }
    assert "ports" not in c
    # /tmp is the one writable place: the heartbeat lives there.
    (tmp,) = [m for m in c["volumeMounts"] if m["mountPath"] == "/tmp"]
    (vol,) = [v for v in pod["volumes"] if v["name"] == tmp["name"]]
    assert "emptyDir" in vol
    env = env_of(docs)
    heartbeat = env["REVERIE_HEARTBEAT_PATH"]["value"]
    assert heartbeat.startswith("/tmp/")
    probe = c["livenessProbe"]
    command = probe["exec"]["command"]
    assert command[0] == "/app/.venv/bin/python"
    assert heartbeat in command[-1]
    assert probe["initialDelaySeconds"] >= 20
    # The file is touched every 10 s and is dead at 60 s; a dead pod restarts within 2 min.
    assert (probe["periodSeconds"], probe["timeoutSeconds"]) == (30, 10)
    assert probe["failureThreshold"] == 3
    assert probe["periodSeconds"] * probe["failureThreshold"] <= 120


def test_settings_are_strings_and_empty_ones_stay(tmp_path: Path) -> None:
    # An empty reflect schedule means "evolve only"; dropping it would bring back `@due`.
    vals = values(
        env__REVERIE_REFLECT_SCHEDULE="",
        env__REVERIE_EVOLVE_SCHEDULE="30 2 * * *",
        env__REVERIE_SHARE=True,
        env__REVERIE_MAX_PARALLEL=3,
    )
    env = env_of(render(vals, tmp_path))
    assert env["REVERIE_REFLECT_SCHEDULE"] == {
        "name": "REVERIE_REFLECT_SCHEDULE",
        "value": "",
    }
    assert env["REVERIE_EVOLVE_SCHEDULE"]["value"] == "30 2 * * *"
    assert env["REVERIE_SHARE"]["value"] == "true"
    assert env["REVERIE_MAX_PARALLEL"]["value"] == "3"


def test_heartbeat_path_is_the_charts(tmp_path: Path) -> None:
    err = render_error(values(env__REVERIE_HEARTBEAT_PATH="/var/hb"), tmp_path)
    assert "REVERIE_HEARTBEAT_PATH" in err


def test_service_account_annotations(tmp_path: Path) -> None:
    role = "arn:aws:iam::123456789012:role/reverie"
    docs = render(
        values(serviceAccount={"annotations": {"eks.amazonaws.com/role-arn": role}}),
        tmp_path,
    )
    assert one(docs, "ServiceAccount")["metadata"]["annotations"] == {
        "eks.amazonaws.com/role-arn": role
    }


def test_image(tmp_path: Path) -> None:
    docs = render(
        values(image={"repository": "registry.example/c", "tag": "1.2"}), tmp_path
    )
    assert container(docs)["image"] == "registry.example/c:1.2"


def test_image_default_is_the_published_one(tmp_path: Path) -> None:
    app_version = yaml.safe_load((CHART / "Chart.yaml").read_text())["appVersion"]
    assert container(render(BASE, tmp_path))["image"] == (
        f"ghcr.io/jordiboehme/crystalline-reverie:{app_version}"
    )


# --- The liveness probe's own judgement ------------------------------------------------------


def probe_code(tmp_path: Path) -> tuple[str, str]:
    docs = render(BASE, tmp_path)
    code = container(docs)["livenessProbe"]["exec"]["command"][-1]
    return code, env_of(docs)["REVERIE_HEARTBEAT_PATH"]["value"]


def run_probe(code: str, path: str, file: Path) -> int:
    return subprocess.run(
        [sys.executable, "-I", "-c", code.replace(path, str(file))],
        capture_output=True,
        check=False,
    ).returncode


def test_probe_passes_on_a_fresh_heartbeat(tmp_path: Path) -> None:
    code, path = probe_code(tmp_path)
    file = tmp_path / "hb"
    file.touch()
    assert run_probe(code, path, file) == 0


def test_probe_fails_on_a_stale_or_missing_heartbeat(tmp_path: Path) -> None:
    code, path = probe_code(tmp_path)
    file = tmp_path / "hb"
    assert run_probe(code, path, file) != 0
    file.touch()
    old = time.time() - 61
    os.utime(file, (old, old))
    assert run_probe(code, path, file) != 0


# --- Resources -------------------------------------------------------------------------------


def test_default_resources_are_complete(tmp_path: Path) -> None:
    assert container(render(BASE, tmp_path))["resources"] == {
        "requests": {"cpu": "100m", "memory": "256Mi", "ephemeral-storage": "64Mi"},
        "limits": {"cpu": "1", "memory": "512Mi", "ephemeral-storage": "128Mi"},
    }


def test_tmp_fits_in_the_ephemeral_storage_limit(tmp_path: Path) -> None:
    docs = render(BASE, tmp_path)
    pod = one(docs, "Deployment")["spec"]["template"]["spec"]
    (tmp,) = [v for v in pod["volumes"] if v["name"] == "tmp"]
    assert tmp["emptyDir"]["sizeLimit"] == "16Mi"
    assert container(docs)["resources"]["limits"]["ephemeral-storage"] == "128Mi"


@pytest.mark.parametrize("limit", ["memory", "cpu"])
@pytest.mark.parametrize("unset", [None, ""])
def test_a_missing_limit_refuses_to_render(
    limit: str, unset: str | None, tmp_path: Path
) -> None:
    vals = values()
    vals["resources"] = {"limits": {limit: unset}}
    assert f"resources.limits.{limit}" in render_error(vals, tmp_path)


def test_a_nulled_resources_block_refuses_to_render(tmp_path: Path) -> None:
    vals = values()
    vals["resources"] = None
    err = render_error(vals, tmp_path)
    assert "resources.limits.memory" in err and "resources.limits.cpu" in err
    assert "nil pointer" not in err


def test_resources_override_is_passed_through(tmp_path: Path) -> None:
    custom = {
        "requests": {"cpu": "250m", "memory": "512Mi", "ephemeral-storage": "32Mi"},
        "limits": {"cpu": "2", "memory": "1Gi", "ephemeral-storage": "256Mi"},
    }
    vals = values(resources=custom)
    assert container(render(vals, tmp_path))["resources"] == custom
