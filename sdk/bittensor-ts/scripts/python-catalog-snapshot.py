
"""Dump the Python SDK sources of truth that the TypeScript catalogs are generated from.

Used by sdk/bittensor-ts tests so catalog expectations follow the committed Python
metadata snapshot and Python registries instead of hardcoded counts.
"""
import ast
import json
import pathlib
import sys

root = pathlib.Path(__file__).resolve().parents[3]
generated = root / "sdk/python/bittensor/_generated"


def classes(filename):
    return [n for n in ast.parse((generated / filename).read_text()).body if isinstance(n, ast.ClassDef)]


def items(filename, ctor):
    out = {}
    for cls in classes(filename):
        entries = []
        for node in cls.body:
            if isinstance(node, ast.Assign) and isinstance(node.value, ast.Call) and isinstance(node.value.func, ast.Name) and node.value.func.id == ctor:
                container, name = [ast.literal_eval(v) for v in node.value.args[:2]]
                entries.append([node.targets[0].id, container, name])
        if entries:
            out[cls.name] = entries
    return out


calls = {}
call_params = {}
for cls in classes("calls.py"):
    functions = [f for f in cls.body if isinstance(f, ast.FunctionDef) and f.name != "__iter__"]
    if not functions or cls.name == "Call":
        continue
    names = []
    for fn in functions:
        returns = [s for s in fn.body if isinstance(s, ast.Return)]
        if not returns or not isinstance(returns[-1].value, ast.Call):
            continue
        call = returns[-1].value
        module, method = [ast.literal_eval(v) for v in call.args[:2]]
        names.append(fn.name)
        call_params[f"{module}.{method}"] = [ast.literal_eval(k) for k in call.args[2].keys]
    if names:
        calls[cls.name] = names

errors = []
for node in ast.parse((generated / "errors.py").read_text()).body:
    if isinstance(node, ast.AnnAssign) and isinstance(node.target, ast.Name) and node.target.id == "ERRORS":
        for key, value in zip(node.value.keys, node.value.values):
            pallet_index, error_index = ast.literal_eval(key)
            pallet, name, docs = [ast.literal_eval(a) for a in value.args]
            errors.append({"palletIndex": pallet_index, "errorIndex": error_index, "pallet": pallet, "name": name, "docs": docs})

# Read names, mirroring scripts/generate-read-catalog.py.
def eval_expr(node, constants):
    if isinstance(node, ast.Name) and node.id in constants:
        return constants[node.id]
    return ast.literal_eval(node)

reads = []
for path in sorted((root / "sdk/python/bittensor/reads").glob("*.py")):
    tree = ast.parse(path.read_text())
    constants = {}
    for node in tree.body:
        if isinstance(node, ast.Assign) and len(node.targets) == 1 and isinstance(node.targets[0], ast.Name):
            try:
                constants[node.targets[0].id] = ast.literal_eval(node.value)
            except (ValueError, SyntaxError):
                pass
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
            for dec in node.decorator_list:
                if isinstance(dec, ast.Call) and isinstance(dec.func, ast.Name) and dec.func.id == "read":
                    reads.append(eval_expr(dec.args[0], constants))
        if isinstance(node, ast.Expr) and isinstance(node.value, ast.Call) and isinstance(node.value.func, ast.Name) and node.value.func.id in ("scalar_read", "_hyperparam"):
            reads.append(eval_expr(node.value.args[0], constants))

# Intent names: top-level classes registered with @register, keyed by their ``op``
# (mirrors bittensor.intents.registry.REGISTRY / list_tools()).
intents = []
for path in sorted((root / "sdk/python/bittensor/intents").glob("*.py")):
    for node in ast.parse(path.read_text()).body:
        if isinstance(node, ast.ClassDef) and any(isinstance(d, ast.Name) and d.id == "register" for d in node.decorator_list):
            for stmt in node.body:
                targets = stmt.targets if isinstance(stmt, ast.Assign) else [stmt.target] if isinstance(stmt, ast.AnnAssign) else []
                if any(isinstance(t, ast.Name) and t.id == "op" for t in targets) and stmt.value is not None:
                    intents.append(ast.literal_eval(stmt.value))

hyper_tree = ast.parse((root / "sdk/python/bittensor/intents/hyperparameters.py").read_text())
owner_hyperparameters = None
for node in hyper_tree.body:
    targets = node.targets if isinstance(node, ast.Assign) else [node.target] if isinstance(node, ast.AnnAssign) else []
    if any(isinstance(t, ast.Name) and t.id == "OWNER_HYPERPARAMETERS" for t in targets) and node.value is not None:
        owner_hyperparameters = list(ast.literal_eval(node.value).keys())

print(json.dumps({
    "storage": items("storage.py", "Item"),
    "constants": items("constants.py", "Item"),
    "runtimeApi": items("runtime_apis.py", "Method"),
    "calls": calls,
    "callParams": call_params,
    "errors": errors,
    "reads": sorted(reads),
    "intents": sorted(intents),
    "ownerHyperparameters": owner_hyperparameters,
}))
