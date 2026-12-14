"""Check one synthetic first_repeat answer. No model text is executed.

Interpret only a bounded subset of the Python AST, using local values. Report
other solutions as unsupported rather than sending generated code to a shell.
"""

import argparse
import ast
from copy import copy
import json
import re
import sys


EXAMPLES = {(3, 1, 1, 3): 1, (0, 0): 0, (): None, (-2, 4, -2): -2}


class Unsupported(Exception):
    pass


def literal(node: ast.expr) -> int | None:
    if isinstance(node, ast.Constant) and (node.value is None or type(node.value) is int):
        return node.value
    if isinstance(node, ast.UnaryOp) and isinstance(node.op, ast.USub):
        operand = literal(node.operand)
        if operand is not None:
            return -operand
    raise Unsupported


def test_case(node: ast.stmt):
    if not isinstance(node, ast.Assert) or node.msg or not isinstance(node.test, ast.Compare):
        raise Unsupported
    comparison = node.test
    if len(comparison.ops) != 1 or not isinstance(comparison.ops[0], (ast.Eq, ast.Is)):
        raise Unsupported
    call = comparison.left
    if not (isinstance(call, ast.Call) and isinstance(call.func, ast.Name)
            and call.func.id == "first_repeat" and not call.keywords and len(call.args) == 1
            and isinstance(call.args[0], ast.List)):
        raise Unsupported
    expected = literal(comparison.comparators[0])
    if isinstance(comparison.ops[0], ast.Is) and expected is not None:
        raise Unsupported
    return tuple(literal(x) for x in call.args[0].elts), expected


def evaluate(function: ast.FunctionDef, items):
    """Bound execution to a single for-loop, membership tests and a local set."""
    args = function.args
    if (function.name != "first_repeat" or function.decorator_list or args.defaults
            or args.vararg or args.kwarg or args.posonlyargs or args.kwonlyargs
            or len(args.args) != 1 or args.args[0].arg != "items"):
        raise Unsupported
    values = {"items": items}
    unset = object()

    def value(node):
        if isinstance(node, ast.Name):
            return values[node.id]
        if (isinstance(node, ast.Call) and isinstance(node.func, ast.Name)
                and node.func.id == "set" and not node.args and not node.keywords
                and "set" not in values):
            return set()
        if (isinstance(node, ast.Compare) and len(node.ops) == 1
                and isinstance(node.ops[0], (ast.In, ast.NotIn))):
            found = value(node.left) in value(node.comparators[0])
            return not found if isinstance(node.ops[0], ast.NotIn) else found
        return literal(node)

    def run(body, in_loop=False):
        for stmt in body:
            if isinstance(stmt, ast.Assign) and len(stmt.targets) == 1:
                if not isinstance(stmt.targets[0], ast.Name):
                    raise Unsupported
                values[stmt.targets[0].id] = value(stmt.value)
            elif (isinstance(stmt, ast.For) and isinstance(stmt.target, ast.Name)
                  and not in_loop and not stmt.orelse and value(stmt.iter) is items):
                for item in items:
                    values[stmt.target.id] = item
                    result = run(stmt.body, True)
                    if result is not unset:
                        return result
            elif isinstance(stmt, ast.If):
                result = run(stmt.body if value(stmt.test) else stmt.orelse, in_loop)
                if result is not unset:
                    return result
            elif isinstance(stmt, ast.Return):
                return value(stmt.value) if stmt.value else None
            elif isinstance(stmt, ast.Expr) and isinstance(stmt.value, ast.Call):
                call = stmt.value
                if not (isinstance(call.func, ast.Attribute) and call.func.attr == "add"
                        and len(call.args) == 1 and not call.keywords):
                    raise Unsupported
                container = value(call.func.value)
                if type(container) is not set:
                    raise Unsupported
                container.add(value(call.args[0]))
            else:
                raise Unsupported
        return unset

    body = function.body[1:] if ast.get_docstring(function) is not None else function.body
    result = run(body)
    return None if result is unset else result


def check_examples(function: ast.FunctionDef, statements: list[ast.stmt]) -> str:
    """Also handle a sample list, a call, then an unchanged-input assertion."""
    if len(statements) == 1 and isinstance(statements[0], ast.If):
        guard = statements[0]
        if (guard.orelse or ast.dump(guard.test) !=
                ast.dump(ast.parse('__name__ == "__main__"', mode="eval").body)):
            raise Unsupported
        statements = guard.body
    if statements and isinstance(statements[-1], ast.Expr):
        # Recognize a final literal-only status print. Do not execute it or
        # treat the declared status as a test result.
        status = statements[-1].value
        if (isinstance(status, ast.Call) and isinstance(status.func, ast.Name)
                and status.func.id == "print" and not status.keywords and len(status.args) == 1
                and isinstance(status.args[0], ast.Constant) and type(status.args[0].value) is str):
            statements = statements[:-1]
    cases = []
    while statements:
        stmt, *statements = statements
        if isinstance(stmt, ast.Assert):
            cases.append(test_case(stmt))
            continue
        if not (isinstance(stmt, ast.Assign) and len(stmt.targets) == 1
                and isinstance(stmt.targets[0], ast.Name) and isinstance(stmt.value, ast.List)
                and len(statements) >= 2):
            raise Unsupported
        name = stmt.targets[0].id
        if name in ("first_repeat", "set", "list", "print"):
            raise Unsupported
        items = [literal(e) for e in stmt.value.elts]
        snapshot = None
        if isinstance(copy := statements[0], ast.Assign):
            statements = statements[1:]
            if not (len(copy.targets) == 1 and isinstance(copy.targets[0], ast.Name)
                    and copy.targets[0].id not in {name, "list", "print", "first_repeat", "set"}
                    and isinstance(copy.value, ast.Call) and isinstance(copy.value.func, ast.Name)
                    and copy.value.func.id == "list" and not copy.value.keywords
                    and len(copy.value.args) == 1 and isinstance(copy.value.args[0], ast.Name)
                    and copy.value.args[0].id == name and len(statements) >= 2):
                raise Unsupported
            snapshot = copy.targets[0].id
        operation, check, *statements = statements
        if not (isinstance(operation, ast.Expr) and isinstance(operation.value, ast.Call)
                and isinstance(operation.value.func, ast.Name) and operation.value.func.id == "first_repeat"
                and not operation.value.keywords and len(operation.value.args) == 1
                and isinstance(operation.value.args[0], ast.Name) and operation.value.args[0].id == name
                and isinstance(check, ast.Assert) and not check.msg and isinstance(check.test, ast.Compare)
                and isinstance(check.test.left, ast.Name) and check.test.left.id == name
                and len(check.test.ops) == 1 and isinstance(check.test.ops[0], ast.Eq)):
            raise Unsupported
        right = check.test.comparators[0]
        if isinstance(right, ast.List):
            expected_list = [literal(e) for e in right.elts]
        elif isinstance(right, ast.Name) and right.id == snapshot:
            expected_list = list(items)
        else:
            raise Unsupported
        evaluate(function, items)
        if items != expected_list:
            return "failed"
    if not EXAMPLES.items() <= set(cases):
        return "missing_examples"
    for items, expected in [*cases, ((4, 5, 6), None), ((-1, 0, 8, 0, -1), 0)]:
        # A fresh list for every case also verifies that inputs are unchanged.
        sample = list(items)
        actual = evaluate(function, sample)
        if tuple(sample) != items:
            return "failed"
        if type(actual) is not type(expected) or actual != expected:
            return "failed"
    return "passed"


def checked_program(program: ast.Module):
    function, *assertions = program.body
    if not isinstance(function, ast.FunctionDef) or getattr(function, "type_params", []):
        raise Unsupported
    for n in ast.walk(program):
        if not isinstance(n, (
            ast.Module, ast.FunctionDef, ast.arguments, ast.arg, ast.Name, ast.Constant,
            ast.Return, ast.For, ast.If, ast.Assert, ast.Expr, ast.Call, ast.Attribute,
            ast.Assign, ast.Load, ast.Store, ast.List, ast.Compare, ast.In, ast.NotIn,
            ast.Eq, ast.Is, ast.UnaryOp, ast.USub, ast.Subscript, ast.BinOp, ast.BitOr,
        )):
            raise Unsupported
        if isinstance(n, ast.Attribute) and n.attr != "add":
            raise Unsupported
        if isinstance(n, ast.Call) and not (
            (isinstance(n.func, ast.Name) and n.func.id in ("set", "first_repeat", "list", "print"))
            or (isinstance(n.func, ast.Attribute) and n.func.attr == "add")
        ):
            raise Unsupported
    # Function annotations are not executed or relied on by this interpreter.
    for annotation in [function.returns, *(a.annotation for a in function.args.args)]:
        if annotation and any(not isinstance(n, (
            ast.Name, ast.Constant, ast.Load, ast.BinOp, ast.BitOr, ast.Subscript,
        )) for n in ast.walk(annotation)):
            raise Unsupported
    return function, assertions


def signature(function: ast.FunctionDef) -> str:
    """Compare the entire function except for its optional leading docstring."""
    normalized = copy(function)
    if ast.get_docstring(function, clean=False) is not None:
        normalized.body = function.body[1:]
    return ast.dump(normalized)


def code_block_count(text: str) -> int:
    return len(re.findall(r"^[ \t]*(?:`{3,}|~{3,})", text, re.M)) // 2


def verify_code(text: str) -> str:
    blocks = re.findall(r"^[ \t]*```(?:python3?|py)?[ \t]*\r?\n(.*?)^[ \t]*```[ \t]*\r?$",
                        text, re.S | re.I | re.M)
    # Reject stray or foreign fences, even when a complete answer is present.
    if (len(blocks) not in (1, 2) or text.count("```") != 2 * len(blocks)
            or re.search(r"^[ \t]*~{3,}", text, re.M) or sum(map(len, blocks)) > 6000):
        return "unsupported"
    try:
        programs = [ast.parse(block) for block in blocks]
        if sum(1 for program in programs for _ in ast.walk(program)) > 600:
            raise Unsupported
        parts = [checked_program(program) for program in programs]
        if len(parts) == 2:
            (first, a), (second, b) = parts
            if bool(a) == bool(b) or signature(first) != signature(second):
                raise Unsupported
            # Validate each function independently against every supplied test
            # and every extra case, even when one copy has no test statements.
            assertions = a or b
            results = [check_examples(f, assertions) for f in (first, second)]
            return results[0] if results[0] == results[1] else "unsupported"
        return check_examples(*parts[0])
    except (ValueError, SyntaxError, Unsupported, KeyError, TypeError, RecursionError):
        return "unsupported"


def code_report(text: str):
    return {"outcome": verify_code(text), "code_block_count": code_block_count(text)}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--json", action="store_true", help="include the observed block count")
    args = parser.parse_args()
    report = code_report(sys.stdin.read())
    print(json.dumps(report) if args.json else report["outcome"])
    raise SystemExit(report["outcome"] != "passed")
