import hmac
import os
import signal
import time

from tasks import connect, sign

RELEASE = f"{os.environ['MURU_APP']}@{os.environ['MURU_RELEASE']}"
CLAIM = """
UPDATE jobs SET state = 'working'
WHERE id = (SELECT id FROM jobs WHERE state = 'queued' ORDER BY id LIMIT 1)
RETURNING id, text, signature
"""
stopping = False


def stop(signum, frame):
    global stopping
    stopping = True


def work(text):
    time.sleep(2)
    return f"{text.upper()} ({len(text)} characters)"


signal.signal(signal.SIGTERM, stop)
db = connect()
print(f"worker for {RELEASE} is waiting for jobs")

while not stopping:
    claimed = db.execute(CLAIM).fetchall()

    if not claimed:
        time.sleep(0.5)
        continue

    job, text, signature = claimed[0]

    if hmac.compare_digest(signature, sign(text)):
        result = work(text)
    else:
        result = "refused: not signed with this key"

    done = "UPDATE jobs SET state = 'done', result = ?, done_by = ? WHERE id = ?"
    db.execute(done, (result, RELEASE, job))
    print(f"job {job} done: {result}")

print(f"worker for {RELEASE} stopped")
