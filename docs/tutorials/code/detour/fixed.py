from html import escape
from urllib.parse import parse_qs

import muru

PAGE = """<!doctype html>
<html>
<head><title>Welcome</title></head>
<body>
<h1>{greeting}</h1>
<p>Served by {app}@{release}</p>
</body>
</html>
"""


def application(environ, start_response):
    where = muru.context()
    query = parse_qs(environ["QUERY_STRING"])
    name = query.get("name", ["visitor"])[0]
    greeting = f"Welcome, {escape(name)}"
    page = PAGE.format(greeting=greeting, app=where.app, release=where.release)
    start_response("200 OK", [("Content-Type", "text/html; charset=utf-8")])
    return [page.encode()]
