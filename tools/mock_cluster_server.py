#!/usr/bin/env python3
"""Mock cluster API for testing the firmware's network path.

Serves the contract cluster-net expects, as compact JSON:

    GET /cluster/{f0|f1|f1b|f2|f4|f6}   one Cluster
    GET /layout                          every cluster (hosts/tests only)

Data comes from simulator/assets/layout.json (generated from
cluster_core::sample, the same data the firmware boots with). Standard library only.

    python3 tools/mock_cluster_server.py --port 8080 --shuffle --fill f0

then build the firmware with CLUSTER_API_URL=http://<this-host>:8080.
"""

import argparse
import json
import random
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

CLUSTER_IDS = ("f0", "f1", "f1b", "f2", "f4", "f6")
MAX_SEATS_PER_CLUSTER = 270  # cluster_core::constants::MAX_SEATS_PER_CLUSTER
STATUSES = ("free", "taken", "broken", "reported")
DEFAULT_LAYOUT = Path(__file__).resolve().parent.parent / "simulator/assets/layout.json"


def fill_cluster(cluster, cluster_id):
    """Pad a cluster to MAX_SEATS_PER_CLUSTER seats (worst-case response size)."""
    seats = cluster["seats"]
    n = len(seats)
    while len(seats) < MAX_SEATS_PER_CLUSTER:
        i = len(seats)
        seats.append({
            # Full MAX_SEAT_ID_LENGTH (8 chars) so the padded response is the worst case.
            "id": f"{cluster_id}x{i:0{7 - len(cluster_id)}d}",
            "kind": "mac",
            "status": "free",
            "x": (i * 3) % 80,
            "y": 5 + (i // 27) * 5,
        })
    return len(seats) - n


def make_handler(layout, shuffle):
    class Handler(BaseHTTPRequestHandler):
        def do_GET(self):
            if self.path == "/layout":
                body = layout
            elif self.path.startswith("/cluster/") and self.path[9:] in CLUSTER_IDS:
                body = layout[self.path[9:]]
                if shuffle:
                    for seat in body["seats"]:
                        seat["status"] = random.choices(STATUSES, weights=(5, 12, 1, 1))[0]
            else:
                self.send_error(404, "unknown path")
                return

            data = json.dumps(body, separators=(",", ":")).encode()
            print(f"{self.client_address[0]} GET {self.path} -> 200 ({len(data)} B)", flush=True)
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

        def log_request(self, code="-", size="-"):
            pass  # successful requests are logged in do_GET with their size

        def log_error(self, fmt, *args):
            print(f"{self.client_address[0]} {self.requestline!r}: {fmt % args}", flush=True)

    return Handler


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--port", type=int, default=8080)
    parser.add_argument("--bind", default="0.0.0.0")
    parser.add_argument("--layout", type=Path, default=DEFAULT_LAYOUT)
    parser.add_argument("--shuffle", action="store_true",
                        help="randomise seat statuses on every request")
    parser.add_argument("--fill", action="append", default=[], choices=CLUSTER_IDS,
                        help="pad this cluster to 270 seats (repeatable)")
    args = parser.parse_args()

    layout = json.loads(args.layout.read_text())
    for cluster_id in args.fill:
        added = fill_cluster(layout[cluster_id], cluster_id)
        print(f"{cluster_id}: padded with {added} seats", flush=True)

    for cluster_id in CLUSTER_IDS:
        size = len(json.dumps(layout[cluster_id], separators=(",", ":")))
        print(f"/cluster/{cluster_id}: {len(layout[cluster_id]['seats'])} seats, {size} B",
              flush=True)

    server = ThreadingHTTPServer((args.bind, args.port), make_handler(layout, args.shuffle))
    print(f"listening on http://{args.bind}:{args.port}", flush=True)
    server.serve_forever()


if __name__ == "__main__":
    main()
