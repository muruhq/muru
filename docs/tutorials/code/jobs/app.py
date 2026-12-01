from tasks import connect, sign


def application(environ, start_response):
    db = connect()

    if environ["REQUEST_METHOD"] == "POST":
        size = int(environ.get("CONTENT_LENGTH") or 0)
        text = environ["wsgi.input"].read(size).decode()
        insert = "INSERT INTO jobs (text, signature) VALUES (?, ?)"
        job = db.execute(insert, (text, sign(text))).lastrowid
        body = f"queued job {job}\n"
    else:
        jobs = db.execute("SELECT id, state, result, done_by FROM jobs ORDER BY id")
        body = "".join(
            f"job {job}: {result} (by {done_by})\n" if state == "done" else f"job {job}: {state}\n"
            for job, state, result, done_by in jobs
        )

    db.close()
    start_response("200 OK", [("Content-Type", "text/plain")])
    return [(body or "no jobs yet\n").encode()]
