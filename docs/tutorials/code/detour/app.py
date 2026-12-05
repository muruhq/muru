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
    page = PAGE.format(greeting="Welcome", app=where.app, release=where.release)
    start_response("200 OK", [("Content-Type", "text/html; charset=utf-8")])
    return [page.encode()]
