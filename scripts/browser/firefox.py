# Opens firefox.html in the Firefox of the desktop, with a profile of its own (`profile`): it serves that page, with what
# it asks for, from the folder it is run in, and leaves there what the page tells, each thing in a file. It ends as
# Firefox does. Run by check.mjs, with what the page is told after its #:
#
#   python3 -c "$(cat firefox.py)" TOLD
import http.server
import os
import subprocess
import sys
import threading


class Site(http.server.SimpleHTTPRequestHandler):
    def do_POST(self):
        name = os.path.basename(self.path)
        with open(f"{name}.part", "wb") as file:
            file.write(self.rfile.read(int(self.headers["Content-Length"])))
        # (whole, or not there)
        os.rename(f"{name}.part", name)
        self.send_response(204)
        self.end_headers()

    def log_message(self, *_):
        pass


# At any port that is free, for that machine alone
site = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Site)
threading.Thread(target=site.serve_forever, daemon=True).start()
page = f"http://127.0.0.1:{site.server_port}/#{sys.argv[1]}"
subprocess.run(["firefox", "--profile", os.path.abspath("profile"), page])
