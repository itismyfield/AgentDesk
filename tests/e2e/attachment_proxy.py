import socket
import ssl
import subprocess
import tempfile

with tempfile.TemporaryDirectory() as folder:
    def openssl(*args):
        subprocess.run(["openssl", *args], cwd=folder, check=True)

    openssl("req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256",
            "-nodes", "-keyout", "ca.key", "-out", "ca.pem", "-subj", "/CN=Fixture CA",
            "-addext", "basicConstraints=critical,CA:TRUE")
    openssl("req", "-new", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256",
            "-nodes", "-keyout", "cdn.key", "-out", "cdn.csr", "-subj", "/CN=cdn.discordapp.com")
    with open(folder + "/extensions", "w") as out:
        out.write("subjectAltName=DNS:cdn.discordapp.com\nbasicConstraints=CA:FALSE\n")
    openssl("x509", "-req", "-in", "cdn.csr", "-CA", "ca.pem", "-CAkey", "ca.key",
            "-CAcreateserial", "-out", "cdn.pem", "-extfile", "extensions")
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    context.load_cert_chain(folder + "/cdn.pem", folder + "/cdn.key")
    with socket.create_server(("127.0.0.1", 0)) as server:
        print(server.getsockname()[1], folder + "/ca.pem", flush=True)
        conn, _ = server.accept()
        with conn:
            def request(stream):
                with stream.makefile("rb") as reader:
                    line = reader.readline()
                    while reader.readline() not in (b"", b"\r\n"):
                        pass
                    return line.split()[:2]

            assert request(conn) == [b"CONNECT", b"cdn.discordapp.com:443"]
            conn.sendall(b"HTTP/1.1 200 Connection Established\r\n\r\n")
            with context.wrap_socket(conn, server_side=True) as tls:
                assert request(tls) == [b"GET", b"/attachments/9284/1/one.txt"]
                tls.sendall(b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\none")
