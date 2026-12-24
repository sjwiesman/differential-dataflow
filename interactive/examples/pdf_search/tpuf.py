"""Validate turbopuffer JSON and compile it to DDIR. Only final rows cross the wire."""

import json
import math

from ranked import atom, normalized


def require(test, message):
    if not test:
        raise ValueError(message)


def options(obj, allowed):
    require(isinstance(obj, dict), "expected a JSON object")
    extra = obj.keys() - set(allowed.split())
    require(not extra, f"unsupported options: {', '.join(sorted(extra))}")


def names(value):
    require(isinstance(value, list) and all(isinstance(n, str) for n in value), "expected attribute names")
    return value


def text_query(expr):
    opts = expr[3] if len(expr) == 4 else {}
    options(opts, "last_as_prefix")
    prefix = opts.get("last_as_prefix", False)
    require(type(prefix) is bool, "last_as_prefix must be boolean")
    return normalized(expr[2]), int(prefix)


def numeric(value):
    require(type(value) in (int, float) and math.isfinite(value), "expected a finite number")
    return value


def limits(body):
    require(not ("limit" in body and "top_k" in body), "use either limit or top_k")
    value = body.get("limit", body.get("top_k", 10))
    per = None
    if isinstance(value, dict) and "limit" in body:
        options(value, "total per")
        if "per" in value:
            per = value["per"]
            options(per, "attributes limit")
            require(
                names(per.get("attributes")) and type(per.get("limit")) is int and per["limit"] > 0,
                "limit.per needs attributes and a positive limit",
            )
        value = value.get("total")
    start = body.get("offset", 0)
    require(
        type(value) is int and type(start) is int and start >= 0 and value > 0 and start + value <= 10000,
        "expected a positive limit and a nonnegative offset totaling at most 10000",
    )
    return start, start + value, per


def product(fields):
    return "(" + ", ".join(fields) + ")"


def literal(value):
    # Only validated numbers enter DDP source. Strings are lists of code points.
    if isinstance(value, list):
        return "[" + ",".join(map(str, value)) + "]" if value else "[] : List(int)"
    return str(value)


def scalar(value):
    require(not isinstance(value, list), "expected a scalar")
    return product(map(literal, atom(value)))


def combine(parts, op, default):
    if not parts:
        return default
    expr = parts[0]
    for part in parts[1:]:
        expr = f"({expr}, {part}) {op}"
    return expr


def number(v):
    return f"({v}.1 to_float, {v}.2) add"


def descending(v):
    # Reverse lexicographic order, including when one string prefixes another.
    return f"({v}.0 neg, ({v}.1,-1) xor, {v}.2 neg, ({v}.3 map (c -> c neg), [1]) append)"


def glob(pattern):
    """Compile a shell wildcard pattern to a DDIR fold over Unicode code points."""
    steps = []
    i = 0
    while i < len(pattern):
        char = pattern[i]
        i += 1
        if char == "*":
            if not steps or steps[-1] is not None:
                steps.append(None)
        elif char == "?":
            steps.append("1")
        elif char == "[" and (end := pattern.find("]", i + (pattern[i : i + 1] == "!") + 1)) >= 0:
            invert = pattern[i] == "!"
            i += invert
            choices = []
            while i < end:
                lo = ord(pattern[i])
                if i + 2 < end and pattern[i + 1] == "-":
                    hi = ord(pattern[i + 2])
                    choices.append(f"((c,{lo}) ge,(c,{hi}) le) and")
                    i += 3
                else:
                    choices.append(f"(c,{lo}) eq")
                    i += 1
            i = end + 1
            test = combine(choices, "or", "0")
            steps.append(f"({test},0) eq" if invert else test)
        else:
            steps.append(f"(c,{ord(char)}) eq")
    initial = ["1"]
    bindings = ["let p0 = 0 in"]
    for j, step in enumerate(steps, 1):
        initial.append(initial[-1] if step is None else "0")
        update = f"(p{j - 1}, prev.{j}) or" if step is None else f"(prev.{j - 1}, {step}) and"
        bindings.append(f"let p{j} = {update} in")
    state = product(f"p{j}" for j in range(len(initial)))
    return f"({product(initial)}, s) fold ((prev,c) -> {' '.join(bindings)} {state}) .{len(steps)}"


def text_test(column, expr, prefix_only=False):
    text, prefix = text_query(expr)
    query = f'let wanted = {literal(list(text))} split " " map (w -> (w len,w)) filter in '
    if expr[1] == "ContainsTokenSequence":
        # The outer list preserves array element boundaries. Out-of-range
        # get yields an empty token, which cannot equal a query word.
        return (
            query
            + f"""
            let offsets = ((0,wanted len) range,wanted) zip in
            ((wanted len,0) gt, (offsets,{column}) cap_list map ((qs,seq) ->
                ((qs,seq),(0,seq len) range) cap_list map (((qs,seq),i) ->
                    ((seq,i),qs) cap_list map (((seq,i),(j,w)) ->
                        (((i,j) add,seq) get,w) eq) fold_all) fold_any) fold_any) and"""
        )
    parts = []
    if not prefix_only:
        op = "fold_all" if expr[1] == "ContainsAllTokens" else "fold_any"
        parts.append(f"""let exact = ((wanted len,{prefix}) sub, ((0,wanted len) range,wanted) zip)
              cap_list map ((n,(i,w)) -> ((i,n) lt,w)) filter in
              (words,exact) cap_list map ((ws,q) ->
                  (q,ws) cap_list map ((term,w) -> (term,w) eq) fold_any) {op}""")
    if prefix:
        parts.append("""let last = ((wanted len,1) sub,wanted) get in
            let chars = ((0,last len) range,last) zip in
            (chars,words) cap_list map ((cs,w) ->
                (w,cs) cap_list map ((word,(i,c)) -> ((i,word) get,c) eq) fold_all) fold_any""")
    test = combine(parts, "and" if expr[1] == "ContainsAllTokens" else "or", "0")
    return query + f"let words = {column} flatten in ((wanted len,0) gt,{test}) and"


class Plan:
    """One downstream dataflow over the live BM25 scores and requested columns."""

    def __init__(self, index):
        self.index = index
        self.lines = []
        self.inputs = {}
        self.columns = {}
        self.clauses = []
        self.page = (0, 0)
        self.seed = False

    def bind(self, expr):
        name = f"r{len(self.lines)}"
        self.lines.append(f"let {name} = {expr};")
        return name

    def source(self, trace, shape):
        if trace not in self.inputs:
            self.inputs[trace] = self.bind(f"input {len(self.inputs)} : {shape}")
        return self.inputs[trace]

    def column(self, name, kind):
        require(isinstance(name, str), "expected an attribute name")
        col = self.index.column(name, kind)
        self.columns[name, kind] = col
        return self.source(f"{col.program}::data", f"(int,{col.shape})")

    def program(self, output):
        if output is None:
            return None  # The resident BM25 program already emitted final positions.
        bindings = " ".join(f"{i}={trace}" for i, trace in enumerate(self.inputs))
        return "\n".join(
            [
                f"load request {bindings} begin",
                *self.lines,
                f'output "result" = {output};',
                "request end-load",
            ]
        )

    def execute(self, output):
        rows = self.index.execute(
            self.program(output), self.columns.values(), self.clauses, self.page, self.seed
        )
        # Workers can return ranks in any order. DDIR has already assigned each slot.
        result = [None] * len(rows)
        for row in rows:
            pos, value = row.split(" val=")
            result[int(pos)] = json.loads(
                value.replace("tuple(", "[").replace("list(", "[").replace(")", "]")
            )
        return result


def top(plan, candidates, start, end):
    """Input is (sort key, payload). Keep local winners, then rank and page globally."""
    local = plan.bind(
        f"{candidates} | map((priority, payload) -> ((payload.0,8192) div, (priority,payload))) "
        f"| reduce(limit {end}, (_,vals) -> vals)"
    )
    return plan.bind(
        f"{local} | map((_,v) -> ((),v)) "
        f"| reduce(limit {end}, (_,vals) -> ((0,vals len) range, vals) zip "
        f"map ((i,((_,payload),_)) -> ((i,{start}) ge, (((i,{start}) sub,payload),1))) filter) "
        "| map((_,v) -> v)"
    )


class Request:
    """Lower one JSON body to DDIR sources, joins, scalar expressions and reductions.

    A sparse BM25 expression only visits matching document IDs. A score that
    can be positive without any matching terms needs the full document domain.
    """

    def __init__(self, plan):
        self.plan = plan
        self.fields = {}
        self.scan = False
        self.first = len(plan.clauses)

    def field(self, name, kind="value"):
        source = self.plan.column(name, kind)
        return self.fields.setdefault(source, f"v{len(self.fields)}")

    def scalar_field(self, name):
        value = self.field(name)
        require(list not in self.plan.columns[name, "value"].types, "expected a scalar attribute")
        return value

    def predicate(self, expr):
        require(isinstance(expr, list) and len(expr) >= 2, "expected a filter expression")
        name, op = expr[:2]
        require(isinstance(name, str), "expected a field name")
        if len(expr) == 2:
            if name == "Not":
                return f"({self.predicate(op)},0) eq"
            require(name in ("And", "Or") and isinstance(op, list), "invalid Boolean filter")
            return combine([self.predicate(child) for child in op], name.lower(), str(int(name == "And")))
        require(isinstance(op, str), "expected a filter operator")
        if op in ("ContainsAllTokens", "ContainsAnyToken", "ContainsTokenSequence"):
            require(len(expr) == 3 or (len(expr) == 4 and op != "ContainsTokenSequence"), "bad text filter")
            return text_test(self.field(name, "tokens"), expr)
        require(len(expr) == 3, "expected a three-element filter")
        arg = expr[2]
        if op in ("NotEq", "NotIn", "NotContains", "NotContainsAny", "NotGlob", "NotIGlob"):
            return f"({self.predicate([name, op[3:], arg])},0) eq"
        if op in ("Glob", "IGlob"):
            require(isinstance(arg, str), "glob needs a string")
            values = self.field(name, "folded" if op == "IGlob" else "strings")
            return f"{values} map (s -> {glob(arg.casefold() if op == 'IGlob' else arg)}) fold_any"
        if op in ("In", "ContainsAny"):
            require(isinstance(arg, list), f"{op} needs an array")
            return combine(
                [self.predicate([name, "Eq" if op == "In" else "Contains", v]) for v in arg], "or", "0"
            )
        if op == "Eq" and isinstance(arg, list):
            field = self.field(name, "array")
            tests = [f"({self.field(name)}.0,3) eq", f"({field} len,{len(arg)}) eq"]
            tests.extend(f"(({i},{field}) get,{scalar(v)}) eq" for i, v in enumerate(arg))
            return combine(tests, "and", "0")
        if op in ("Contains", "AnyLt", "AnyLte", "AnyGt", "AnyGte"):
            compare = "eq" if op == "Contains" else op[3:].lower().replace("te", "e")
            return f"{self.field(name, 'array')} map (x -> (x,{scalar(arg)}) {compare}) fold_any"
        require(op in ("Eq", "Lt", "Lte", "Gt", "Gte"), f"unsupported filter or ranking operator: {op}")
        return f"({self.field(name)}, {scalar(arg)}) {op.lower().replace('te', 'e')}"

    def compile_score(self, expr):
        if type(expr) in (float, int):
            self.scan = True
            return repr(float(numeric(expr)))
        require(isinstance(expr, list) and len(expr) >= 2, "expected a ranking expression")
        first, second = expr[:2]
        if first in ("Sum", "Max") and len(expr) == 2:
            require(isinstance(second, list) and second, "empty ranking expression")
            return combine(
                [self.compile_score(child) for child in second], "add" if first == "Sum" else "max", "0.0"
            )
        if first == "Product" and len(expr) == 3:
            weight = numeric(second)
            require(weight >= 0, "negative weight")
            return f"({float(weight)},{self.compile_score(expr[2])}) mul"
        if first == "Attribute" and len(expr) == 2:
            self.scan = True
            v = self.field(second)
            require(
                self.plan.columns[second, "value"].types.keys() <= {float, int},
                "expected numeric attribute",
            )
            return number(v)
        if second == "BM25":
            require(isinstance(first, str) and len(expr) in (3, 4), "invalid BM25 expression")
            text, prefix = text_query(expr)
            slot = len(self.plan.clauses)
            self.plan.clauses.append((slot, first, text, prefix))
            value = f"scores map ((c,x) -> ((c,{slot}) eq,x)) filter fold_add"
            if prefix:
                self.scan = True
                check = text_test(self.field(first, "tokens"), expr, prefix_only=True)
                return f"({value},{check} to_float) add"
            return value
        self.scan = True
        return f"{self.predicate(expr)} to_float"

    def data(self, allowed):
        plan = self.plan
        last = len(plan.clauses)
        if self.first < last:
            source = plan.source("rank::scores", "(int,(int,float))")
            test = f"((c,{self.first}) ge,(c,{last}) lt) and"
            source = plan.bind(f"{source} | filter((c,_) -> {test}) | map((c,(d,x)) -> (d,(c,x)))")
            if self.scan:
                keys = plan.column("id", "keys")
                source = plan.bind(f"{source} + ({keys} | map((d,_) -> (d,(-3,0.0))))")
            if not self.scan and last == self.first + 1:
                source = plan.bind(f"{source} | map((d,v) -> (d,v enlist))")
            else:
                source = plan.bind(f"{source} | collect")
            pattern = "scores"
        else:
            source = plan.column("id", "keys")
            pattern = "_"
        for column, var in self.fields.items():
            source = plan.bind(f"{source} | join({column})")
            pattern = f"({pattern},{var})"
        if allowed:
            source = plan.bind(f"{source} | filter((d,{pattern}) -> {allowed})")
        return source, pattern

    def vector(self, expr):
        require(len(expr) == 3 and isinstance(expr[0], str), "invalid vector expression")
        field, _, target = expr
        require(isinstance(target, list) and target and any(target), "expected nonzero vector")
        vector = self.field(field, "vector")
        dims = self.plan.columns[field, "vector"].types
        require(dims and dims.keys() == {len(target)}, "vector field missing or dimensions differ")
        query = literal([float(numeric(v)) for v in target])

        # Scale before squaring so very large and very small components stay finite.
        def normalized(value):
            return (
                f"let scale = {value} map (x -> x call fabs) fold_max in "
                f"let scaled = (scale,{value}) cap_list map ((m,x) -> (x,m) div) in "
                "let norm = scaled map (x -> (x,x) mul) fold_add call fsqrt in "
                "(norm,scaled) cap_list map ((m,x) -> (x,m) div)"
            )

        distance = (
            f"let a = {normalized(vector)} in let b = {normalized(query)} in "
            "let dot = (a,b) zip map ((x,y) -> (x,y) mul) fold_add in "
            "((0.0,(1.0,dot) sub) max,2.0) min"
        )
        return vector, distance

    def rows(self, body, fast_allowed=True):
        options(
            body,
            "rank_by order_by filters limit top_k offset include_attributes exclude_attributes compute_attributes",
        )
        require(("rank_by" in body) != ("order_by" in body), "specify exactly one rank_by or order_by")
        require(
            not ("include_attributes" in body and "exclude_attributes" in body), "conflicting projections"
        )
        include = body.get("include_attributes", "exclude_attributes" in body)
        if type(include) is not bool:
            include = names(include)
        exclude = names(body.get("exclude_attributes", []))
        rank = body.get("rank_by", body.get("order_by"))
        require(isinstance(rank, list) and rank, "expected rank_by expression")
        orders = rank if isinstance(rank[0], list) else [rank]
        ordered = all(isinstance(o, list) and len(o) == 2 and o[1] in ("asc", "desc") for o in orders)
        start, end, per = limits(body)
        allowed = self.predicate(body["filters"]) if "filters" in body else None
        computed = body.get("compute_attributes", {})
        require(
            isinstance(computed, dict) and not {"id", "$dist"}.intersection(computed),
            "invalid compute_attributes",
        )
        fast = (
            fast_allowed
            and len(rank) == 3
            and rank[1] == "BM25"
            and not (computed or allowed or per)
            and end <= 10
        )
        by_vector = len(rank) >= 2 and rank[1] in ("ANN", "kNN")

        def project(payload):
            key, value, *values = payload
            row = self.plan.index.rows[key]
            item = {"id": row["id"]}
            if include:
                item.update(
                    {k: v for k, v in row.items() if k not in exclude and (include is True or k in include)}
                )
            if not ordered:
                item["$dist"] = value
            item.update({label: x if present else None for label, (present, x) in zip(computed, values)})
            return item

        if fast:
            text, prefix = text_query(rank)
            require(isinstance(rank[0], str), "expected a field name")
            self.plan.clauses.append((-1, rank[0], text, prefix))
            self.plan.page = (start, end)
            return None, project
        self.scan = ordered
        if ordered:
            fields = [(self.scalar_field(field), direction) for field, direction in orders]
            priority = product(
                [v if direction == "asc" else descending(v) for v, direction in fields] + ["d"]
            )
            score = "0.0"
        elif by_vector:
            self.scan = True
            v, score = self.vector(rank)
            allowed = f"({allowed or '1'},({v} len,0) gt) and"
            priority = "(score,d)"
        else:
            score = self.compile_score(rank)
            priority = "(score neg,d)"
        extras = []
        for expr in computed.values():
            if isinstance(expr, list) and len(expr) >= 2 and expr[1] == "VectorDist":
                v, dist = self.vector(expr)
                extras.append(f"(({v} len,0) gt,{dist})")
            else:
                extras.append(f"(1,{self.compile_score(expr)})")
        group = product(self.scalar_field(name) for name in per["attributes"]) if per else "()"
        source, pattern = self.data(allowed)
        payload = product(["d", "score", *extras])
        source = self.plan.bind(
            f"{source} | map((d,{pattern}) -> let score = {score} in ({group},({priority},{payload})))"
        )
        if not ordered and not by_vector:
            source = self.plan.bind(f"{source} | filter((_,(_,p)) -> (p.1,0.0) gt)")
        if per:
            source = self.plan.bind(f"{source} | reduce(limit {min(per['limit'], end)},(_,vs) -> vs)")
        source = self.plan.bind(f"{source} | map((_,v) -> v)")
        ranked = top(self.plan, source, start, end)

        return ranked, project

    def aggregate(self, body):
        options(body, "filters aggregate_by group_by limit top_k offset")
        start, end, per = limits(body)
        require(not per, "limit.per is unsupported on aggregates")
        group = names(body.get("group_by", []))
        specs = body["aggregate_by"]
        require(isinstance(specs, dict) and 1 <= len(specs) <= 8, "expected 1 to 8 aggregations")
        allowed = self.predicate(body["filters"]) if "filters" in body else None
        key = product(self.scalar_field(name) for name in group)
        fields = ["d"]
        outputs = ["vs head .0.0"]
        for label, spec in specs.items():
            require(label not in group, "group and aggregate labels must differ")
            if spec == ["Count"]:
                outputs.append("(1,vs len)" if group else "(1,(vs len,1) sub)")
                continue
            require(
                isinstance(spec, list) and len(spec) == 2 and spec[0] in ("Sum", "Min", "Max", "Avg"),
                "unsupported aggregate",
            )
            op, name = spec
            slot = len(fields)
            fields.append(self.scalar_field(name))
            types = self.plan.columns[name, "value"].types
            vals = f"vs map ((row,_) -> ((row.{slot}.0,0) ne,row.{slot})) filter"
            if op in ("Sum", "Avg"):
                require(types.keys() <= {float, int, bool}, "expected numeric aggregate")
                value = number("v") if float in types or op == "Avg" else "v.1"
                total = f"{vals} map (v -> {value}) fold_add"
                if op == "Avg":
                    outputs.append(f"(({vals} len,0) gt,({total},({vals} len,1) max to_float) div)")
                else:
                    outputs.append(f"(1,{total})")
            else:
                order = "v" if op == "Min" else descending("v")
                # Return the source id for a lossless scalar projection.
                outputs.append(
                    f"(({vals} len,0) gt, vs map ((row,_) -> let v = row.{slot} in "
                    f"((v.0,0) ne,({order},row.0))) filter sort head .1)"
                )
        source, pattern = self.data(allowed)
        items = self.plan.bind(f"{source} | map((d,{pattern}) -> ({key},{product(fields)}))")
        if not group:
            # A single null row keeps the global group alive when no documents
            # match. Count discounts it and every other aggregate ignores nulls.
            self.plan.seed = True
            nulls = product(["d"] + [scalar(None)] * (len(fields) - 1))
            items = self.plan.bind(f'{items} + (input "seed" : (int,()) | map((d,_) -> ((),{nulls})))')
        summary = self.plan.bind(f"{items} | reduce((_,vs) -> ({product(outputs)},1) enlist)")
        if group:
            result = top(self.plan, summary, start, end)
        else:
            result = self.plan.bind(f"{summary} | map((_,v) -> (0,v))")
        rows = self.plan.execute(result)

        def project(payload):
            doc, *values = payload
            item = {name: self.plan.index.rows[doc].get(name) for name in group}
            for (label, spec), (present, value) in zip(specs.items(), values):
                if present:
                    item[label] = (
                        self.plan.index.rows[value][spec[1]] if spec[0] in ("Min", "Max") else value
                    )
            return item

        if group:
            return {"aggregation_groups": [project(row) for row in rows]}
        return {"aggregations": project(rows[0])}


def multi_query(plan, body):
    queries = body["queries"]
    require(isinstance(queries, list) and 1 <= len(queries) <= 16, "expected 1 to 16 queries")
    require(all(isinstance(q, dict) and "queries" not in q for q in queries), "invalid subquery")
    if "rerank_by" not in body:
        options(body, "queries")
        return {"results": [query(plan.index, q) for q in queries]}

    options(body, "queries rerank_by limit top_k")
    expr = body["rerank_by"]
    require(isinstance(expr, list) and len(expr) in (1, 2) and expr[0] == "RRF", "expected RRF")
    require(
        len(queries) >= 2 and all("aggregate_by" not in q for q in queries), "RRF needs two row queries"
    )
    opts = expr[1] if len(expr) == 2 else {}
    options(opts, "rank_constant weights")
    constant = opts.get("rank_constant", 60)
    weights = opts.get("weights", [1] * len(queries))
    require(type(constant) is int and constant > 0, "rank_constant must be a positive integer")
    require(
        isinstance(weights, list) and len(weights) == len(queries) and all(numeric(w) > 0 for w in weights),
        "expected a positive weight per query",
    )
    _, end, per = limits(body)
    require(per is None, "limit.per is unsupported for RRF")
    parts, projections = [], []
    for i, (part, weight) in enumerate(zip(queries, weights)):
        ranked, project = Request(plan).rows(part, fast_allowed=False)
        projections.append(project)
        n = len(part.get("compute_attributes", {}))
        extra = "[] : List((int,float))"
        if n:
            extra = product(f"p.{j + 2} enlist" for j in range(n)) + " append"
        parts.append(
            plan.bind(
                f"{ranked} | map((pos,p) -> (p.0, ({i},pos,({float(weight)},"
                f"({float(constant)},(pos,1) add to_float) add) div,p.1,{extra})))"
            )
        )
    # The source ordinal and position preserve first-seen tie order.
    merged = plan.bind(" + ".join(parts))
    candidates = plan.bind(
        f"{merged} | collect | map((d,vs) -> "
        "let score = vs map (v -> v.2) fold_add in "
        "((score neg,vs head .0,vs head .1),(d,score,vs)))"
    )
    result = top(plan, candidates, 0, end)
    rows = []
    for doc, score, sources in plan.execute(result):
        item = {}
        for i, _, _, distance, extra in sources:
            item.update(projections[i]([doc, distance, *extra]))
        rows.append(item | {"$dist": score})
    return {"rows": rows}


def query(index, body):
    require(isinstance(body, dict), "expected a query object")
    plan = Plan(index)
    if "queries" in body:
        return multi_query(plan, body)
    request = Request(plan)
    if "aggregate_by" in body:
        return request.aggregate(body)
    result, project = request.rows(body)
    return {"rows": [project(payload) for payload in plan.execute(result)]}
