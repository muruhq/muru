import socket
import time

MESSAGE = "Hello again"


def application(environ, start_response):
    if environ["PATH_INFO"] == "/slow":
        time.sleep(3)

    body = f"{MESSAGE} from {socket.gethostname()}\n".encode()
    start_response("200 OK", [("Content-Type", "text/plain")])
    return [body]
