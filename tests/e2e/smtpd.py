import socket,ssl,threading,sys,base64
ctx=ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER);ctx.load_cert_chain(sys.argv[1]+"/pki/srv.pem",sys.argv[1]+"/pki/srv.key")
def h(c):
    try:
        f=c.makefile("rwb",buffering=0);w=lambda s:f.write(s.encode()+b"\r\n");w("220 test ESMTP");tls=False
        while l:=f.readline():
            v=l.decode().strip();u=v.upper()
            if u.startswith("EHLO"):w("250-test\r\n250 "+("AUTH PLAIN" if tls else "STARTTLS"))
            elif u=="STARTTLS":w("220 go");c=ctx.wrap_socket(c,server_side=True);f=c.makefile("rwb",buffering=0);tls=True
            elif u.startswith("AUTH"):
                w("235 ok" if base64.b64decode(v.split()[2]).endswith(b"\0geheim") else "535 bad")
            elif u=="DATA":
                w("354 go");d=b""
                while (l:=f.readline())!=b".\r\n":d+=l
                open(sys.argv[1]+"/sent.eml","ab").write(d);w("250 queued")
            elif u=="QUIT":w("221 bye");return
            else:w("250 ok")
    except OSError:pass
s=socket.create_server(("127.0.0.1",1587))
while True:threading.Thread(target=h,args=(s.accept()[0],),daemon=True).start()
