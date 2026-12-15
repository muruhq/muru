"""Uvicorn with a listening socket for each of its processes.

uvicorn's own `--workers` processes share one listening socket. Here each
opens its own on the same port, as Granian's processes do, and Linux
spreads new connections evenly among them. Run as

    python uvicorn_sockets.py HOST PORT WORKERS APPLICATION
"""

import multiprocessing
import socket
import sys

import uvicorn


def serve(host: str, port: int, application: str) -> None:
    """Run one process of the server on a socket of its own."""

    listener = socket.socket()
    listener.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    listener.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEPORT, 1)
    listener.bind((host, port))

    config = uvicorn.Config(application, access_log=False, log_level="warning")
    uvicorn.Server(config).run(sockets=[listener])


if __name__ == "__main__":
    host, port, workers, application = sys.argv[1:]
    context = multiprocessing.get_context("spawn")
    started = [
        context.Process(target=serve, args=(host, int(port), application))
        for _ in range(int(workers))
    ]

    for process in started:
        process.start()

    for process in started:
        process.join()
