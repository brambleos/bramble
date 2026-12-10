#!/usr/bin/env python3
import importlib.util
import os
import re
import shutil
import socket
import struct
import subprocess
import sys
import tempfile
import threading
import time

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("libstest", os.path.join(HERE, "libs-test.py"))
lt = importlib.util.module_from_spec(spec)
spec.loader.exec_module(lt)

PACKAGES = ["openssl", "erlang", "elixir", "postgresql-client", "postgresql"]

ESCRIPT = r'''#!/usr/bin/env escript
main([Host, Port]) ->
    io:format("sha256 ~s~n", [binary:encode_hex(crypto:hash(sha256, <<"bramble">>))]),
    [{_, _, OpenSSL}] = crypto:info_lib(),
    io:format("crypto ~s~n", [OpenSSL]),
    {ok, _} = application:ensure_all_started(ssl),
    io:format("tls ~p~n", [proplists:get_value(supported, ssl:versions())]),
    {ok, S} = gen_tcp:connect(Host, list_to_integer(Port), [binary, {active, false}], 5000),
    ok = gen_tcp:send(S, <<"GET /hello.txt HTTP/1.0\r\n\r\n">>),
    Reply = recv_all(S, <<>>),
    io:format("http ~s / ~s~n", [hd(binary:split(Reply, <<"\r\n">>)), lists:last(binary:split(Reply, <<"\r\n\r\n">>))]),
    {ok, L} = gen_tcp:listen(7000, [binary, {active, false}, {reuseaddr, true}]),
    io:format("listening on 7000~n"),
    {ok, A} = gen_tcp:accept(L, 20000),
    {ok, Ping} = gen_tcp:recv(A, 0, 5000),
    ok = gen_tcp:send(A, <<Ping/binary, "-pong">>),
    ok = gen_tcp:close(A),
    io:format("accepted ~s~n", [Ping]).

recv_all(S, Acc) ->
    case gen_tcp:recv(S, 0, 5000) of
        {ok, B} -> recv_all(S, <<Acc/binary, B/binary>>);
        {error, closed} -> Acc
    end.
'''

ERL_MODULE = '''-module(m).
-export([main/0]).
main() -> io:format("erlc ~p~n", [lists:sum(lists:seq(1, 100))]).
'''

ELIXIR_MODULE = '''defmodule Hello do
  def hi, do: IO.puts("elixirc #{Enum.sum(1..10)}")
end
'''

SINGLE = ("create function answer() returns int language plpgsql as $$ begin return 6 * 7; end $$;\n"
          "select answer();\n"
          "select to_tsvector('english', 'running dogs');\n")

PGDRIVE = r'''#include <fcntl.h>
#include <libpq-fe.h>
#include <pthread.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <poll.h>
#include <time.h>
#include <unistd.h>

#define SOCK "host=/tmp user=pg dbname=postgres connect_timeout=5 options='-c statement_timeout=10000'"

static int failed;

static void *client(void *arg)
{
    long id = (long)arg;
    char sql[200];
    PGconn *c = PQconnectdb(SOCK);
    if (PQstatus(c) != CONNECTION_OK) {
        printf("client %ld: %s", id, PQerrorMessage(c));
        failed = 1;
        PQfinish(c);
        return 0;
    }
    for (int i = 0; i < 25; i++) {
        snprintf(sql, sizeof sql, "insert into conc(client, n) values (%ld, %d)", id, i);
        PGresult *r = PQexec(c, sql);
        if (PQresultStatus(r) != PGRES_COMMAND_OK) {
            printf("client %ld: %s", id, PQerrorMessage(c));
            failed = 1;
        }
        PQclear(r);
    }
    PQfinish(c);
    return 0;
}

static int run(char *const argv[])
{
    int status;
    pid_t pid = fork();
    if (pid == 0) {
        execv(argv[0], argv);
        _exit(127);
    }
    if (pid < 0 || waitpid(pid, &status, 0) < 0)
        return -1;
    return WIFEXITED(status) ? WEXITSTATUS(status) : 128 + WTERMSIG(status);
}

static void check(const char *what, int status)
{
    printf("pgdrive: %s: %s\n", what, status == 0 ? "ok" : "FAILED");
    if (status != 0)
        failed = 1;
}

static void stuck(const char *sql)
{
    printf("pgdrive: no answer in 15 s to: %s\n", sql);
    failed = 1;
    PGconn *d = PQconnectdb(SOCK);
    PGresult *a = PQexec(d, "select pid || ' ' || backend_type || ' ' || coalesce(state, '-') || ' ' || coalesce(wait_event_type || ':' || wait_event, '-') || ' ' || coalesce(host(client_addr), 'local') || ' ' || left(query, 60) from pg_stat_activity");
    if (PQresultStatus(a) != PGRES_TUPLES_OK)
        printf("pgdrive: a new connection could not ask either: %s", PQerrorMessage(d));
    for (int i = 0; i < PQntuples(a); i++)
        printf("pgdrive: backend %s\n", PQgetvalue(a, i, 0));
    PQclear(a);
    PQfinish(d);
}

static char *one(PGconn *c, const char *sql)
{
    static char out[256];
    out[0] = 0;
    if (!PQsendQuery(c, sql))
        return out;
    time_t end = time(0) + 15;
    while (PQisBusy(c)) {
        struct pollfd p = {PQsocket(c), POLLIN, 0};
        int left = (int)(end - time(0));
        if (left <= 0 || poll(&p, 1, left * 1000) == 0) {
            stuck(sql);
            return out;
        }
        PQconsumeInput(c);
    }
    PGresult *r;
    while ((r = PQgetResult(c))) {
        if (PQresultStatus(r) == PGRES_TUPLES_OK && PQntuples(r) > 0)
            snprintf(out, sizeof out, "%s", PQgetvalue(r, 0, 0));
        PQclear(r);
    }
    return out;
}

int main(int argc, char **argv)
{
    const char *data = argv[1], *log = argv[2];
    int n = atoi(argv[3]), wait = atoi(argv[4]), status;
    pthread_t t[16];
    struct timespec pause = {0, 200000000};

    setvbuf(stdout, 0, _IONBF, 0);
    pid_t pm = fork();
    if (pm == 0) {
        int fd = open(log, O_WRONLY | O_CREAT | O_APPEND, 0600);
        if (fd >= 0) {
            dup2(fd, 1);
            dup2(fd, 2);
        }
        execl("/usr/bin/postgres", "postgres", "-D", data, "-c", "listen_addresses=*", (char *)0);
        _exit(127);
    }
    int up = 0;
    for (int i = 0; i < 150 && !up; i++) {
        up = PQping(SOCK) == PQPING_OK;
        if (!up) {
            if (waitpid(pm, &status, WNOHANG) == pm) {
                printf("pgdrive: the postmaster exited with status %d\n", status);
                return 1;
            }
            nanosleep(&pause, 0);
        }
    }
    printf("pgdrive: postmaster %s\n", up ? "accepting connections" : "NOT accepting connections");
    PGconn *c = up ? PQconnectdb(SOCK) : 0;
    if (c && PQstatus(c) == CONNECTION_OK) {
        printf("pgdrive: server %s", one(c, "show server_version"));
        printf(", shared memory %s\n", one(c, "show dynamic_shared_memory_type"));
        PQclear(PQexec(c, "create table conc(client int, n int)"));
        for (long i = 0; i < n && i < 16; i++)
            pthread_create(&t[i], 0, client, (void *)i);
        for (long i = 0; i < n && i < 16; i++)
            pthread_join(t[i], 0);
        printf("pgdrive: %s rows", one(c, "select count(*) from conc"));
        printf(" from %s concurrent clients\n", one(c, "select count(distinct client) from conc"));
        check("psql over the Unix socket", run((char *[]){"/usr/bin/psql", "-U", "pg", "-d", "postgres", "-tAc", "select 'psql sees ' || count(*) || ' rows' from conc", 0}));
        check("pg_dump over the Unix socket", run((char *[]){"/usr/bin/pg_dump", "-U", "pg", "-f", "dump.sql", "postgres", 0}));
        if (wait > 0) {
            printf("pgdrive: waiting for a TCP client\n");
            int seen = 0;
            for (int i = 0; i < wait * 5 && !seen && !failed; i++) {
                seen = strcmp(one(c, "select count(*) from pg_tables where tablename = 'from_host'"), "1") == 0;
                if (!seen)
                    nanosleep(&pause, 0);
            }
            printf("pgdrive: TCP client %s\n", seen ? one(c, "select addr from from_host") : "never came");
            if (!seen) {
                failed = 1;
                PGresult *a = PQexec(c, "select pid || ' ' || backend_type || ' ' || coalesce(state, '-') || ' ' || coalesce(wait_event_type || ':' || wait_event, '-') || ' ' || coalesce(host(client_addr), 'local') || ' ' || left(query, 50) from pg_stat_activity");
                for (int i = 0; i < PQntuples(a); i++)
                    printf("pgdrive: backend %s\n", PQgetvalue(a, i, 0));
                PQclear(a);
            }
        }
        PQfinish(c);
    } else {
        printf("pgdrive: %s", c ? PQerrorMessage(c) : "no server\n");
        failed = 1;
    }
    kill(pm, SIGINT);
    waitpid(pm, &status, 0);
    printf("pgdrive: postmaster stopped with status %d\n", WIFEXITED(status) ? WEXITSTATUS(status) : 128 + WTERMSIG(status));
    printf("pgdrive: %s\n", failed ? "FAILED" : "passed");
    return failed;
}
'''


def free_port():
    s = socket.socket()
    s.bind(("127.0.0.1", 0))
    port = s.getsockname()[1]
    s.close()
    return port


class HostPostgres:
    def __init__(self, work):
        self.bin = os.environ.get("HOST_PG_BIN") or (os.path.dirname(shutil.which("postgres")) if shutil.which("postgres") else "")
        self.dir = os.path.join(work, "hostpg")
        self.port = free_port()
        self.password = "bramble-test-pw"
        self.ok = False
        if not self.bin or not shutil.which("openssl"):
            return
        os.makedirs(self.dir)
        pw = os.path.join(self.dir, "pw")
        with open(pw, "w") as f:
            f.write(self.password + "\n")
        data = os.path.join(self.dir, "data")
        run = lambda *a: subprocess.run(list(a), check=True, capture_output=True, text=True)
        run(os.path.join(self.bin, "initdb"), "-D", data, "-U", "bramble", f"--pwfile={pw}", "-A", "scram-sha-256")
        run("openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1", "-subj", "/CN=bramble-test",
            "-keyout", os.path.join(data, "server.key"), "-out", os.path.join(data, "server.crt"))
        os.chmod(os.path.join(data, "server.key"), 0o600)
        with open(os.path.join(data, "postgresql.conf"), "a") as f:
            f.write(f"listen_addresses = '127.0.0.1'\nport = {self.port}\nunix_socket_directories = '{self.dir}'\nssl = on\n")
        run(os.path.join(self.bin, "pg_ctl"), "-D", data, "-l", os.path.join(self.dir, "log"), "-w", "start")
        self.data = data
        self.ok = True
        self.psql("create database hostdb")
        self.psql("create table greeting(id int primary key, said text); insert into greeting values (1, 'hello from the host'), (2, 'and again')", "hostdb")

    def psql(self, sql, db="postgres"):
        env = dict(os.environ, PGPASSWORD=self.password)
        return subprocess.run([os.path.join(self.bin, "psql"), "-h", "127.0.0.1", "-p", str(self.port), "-U", "bramble", "-d", db, "-v", "ON_ERROR_STOP=1", "-tAc", sql],
                              check=True, capture_output=True, text=True, env=env).stdout

    def stop(self):
        if self.ok:
            subprocess.run([os.path.join(self.bin, "pg_ctl"), "-D", self.data, "-m", "immediate", "stop"], capture_output=True)
        shutil.rmtree(self.dir, ignore_errors=True)


def build_pgdrive(work, client, libs, pack):
    src = os.path.join(work, "pgdrive.c")
    with open(src, "w") as f:
        f.write(PGDRIVE)
    elf = os.path.join(work, "pgdrive.elf")
    subprocess.run(["zig", "cc", "-target", "aarch64-linux-musl", "-fPIE", "-pie", "-static", "-O2", f"-I{client}/usr/include", src,
                    f"-L{client}/usr/lib", f"-L{libs}/usr/lib", "-lpq", "-lpgcommon", "-lpgport", "-lssl", "-lcrypto", "-lm", "-o", elf], check=True)
    apps = os.path.join(work, "apps")
    os.makedirs(apps)
    subprocess.run([pack, elf, os.path.join(apps, "pgdrive.app"), "--name", "pgdrive", "--version", "1.0", "--permissions", "home,drives,network,shell", "--launchpad", "no", "--stack", "1M"],
                   check=True, capture_output=True)
    return apps


def make_card(path):
    start, size = 2048, 512 << 20
    sectors = size // 512 - start
    part = path + ".part"
    with open(part, "wb") as f:
        f.truncate(sectors * 512)
    subprocess.run(["newfs_msdos", "-F", "32", "-v", "BOOTFS", "-S", "512", "-s", str(sectors), part], check=True, capture_output=True)
    mbr = bytearray(512)
    mbr[446:462] = bytes([0, 0, 0, 0, 0x0C, 0, 0, 0]) + struct.pack("<II", start, sectors)
    mbr[510:512] = b"\x55\xaa"
    with open(path, "wb") as f, open(part, "rb") as p:
        f.write(mbr)
        f.write(bytes((start - 1) * 512))
        shutil.copyfileobj(p, f, 1 << 24)
        f.truncate(size)
    os.remove(part)


def connect_when(g, marker, port, send, timeout=40):
    result = {}

    def run():
        end = time.time() + timeout
        while time.time() < end and marker.encode() not in g.out:
            time.sleep(0.2)
        while time.time() < end:
            try:
                with socket.create_connection(("127.0.0.1", port), timeout=5) as s:
                    s.sendall(send)
                    result["reply"] = s.recv(100)
                    return
            except OSError as e:
                result["error"] = str(e)
                time.sleep(0.5)

    t = threading.Thread(target=run, daemon=True)
    t.start()
    return t, result


def main():
    pack, libs_pkgs, servers, client_stage, libs_root, cpio, qemu = (os.path.abspath(sys.argv[1]), os.path.abspath(sys.argv[2]), os.path.abspath(sys.argv[3]),
                                                                    os.path.abspath(sys.argv[4]), os.path.abspath(sys.argv[5]), os.path.abspath(sys.argv[6]), sys.argv[7:])
    card = "raspi3b" in qemu
    dirs = {"openssl": libs_pkgs}
    versions = {n: open(os.path.join(dirs.get(n, servers), f"{n}.version")).read().strip() for n in PACKAGES}
    work = tempfile.mkdtemp(prefix="bramble-servers-")
    root = os.path.join(work, "www")
    os.makedirs(root)
    apps = build_pgdrive(work, client_stage, libs_root, pack)
    subprocess.run([sys.executable, "-I", os.path.join(HERE, "mkcpio.py"), cpio, f"apps={apps}"], check=True, capture_output=True)
    for name, data in {"hello.txt": "hello from the host\n", "t.escript": ESCRIPT, "m.erl": ERL_MODULE, "hello.ex": ELIXIR_MODULE, "single.sql": SINGLE}.items():
        with open(os.path.join(root, name), "w") as f:
            f.write(data)
    key = os.path.join(work, "test.key")
    subprocess.run([sys.executable, "-I", os.path.join(HERE, "pkgrepo.py"), "keygen", key], check=True, capture_output=True)
    public = lt.repo.public_key(lt.repo.read_key(key)).hex()
    lt.publish(work, root, key, [(n, versions[n], os.path.join(dirs.get(n, servers), f"{n}.pkg")) for n in PACKAGES], 100)
    httpd = lt.net.serve(root)
    url = f"http://10.0.2.2:{httpd.server_address[1]}"
    fwd_erl, fwd_pg = free_port(), free_port()
    forwards = f"hostfwd=tcp:127.0.0.1:{fwd_erl}-:7000,hostfwd=tcp:127.0.0.1:{fwd_pg}-:5432"
    if card:
        sd = os.path.join(work, "sd.img")
        make_card(sd)
        qemu = qemu + ["-drive", f"if=sd,format=raw,file={sd}", "-netdev", f"user,id=n0,{forwards}", "-device", "usb-net,netdev=n0,mac=52:54:00:12:34:56"]
    else:
        qemu = [a.replace("user,id=n0", f"user,id=n0,{forwards}") for a in qemu]
    host = HostPostgres(work)
    results, gaps = [], []
    current = {}

    def boot(name, body):
        g = lt.net.Guest(qemu)
        current["g"] = g
        g.deadline = time.time() + 600
        r = lt.Run(g)
        start = time.time()
        try:
            if card:
                if not g.pump("bramble login: ", 180):
                    g.fail("no login prompt")
                if not g.pump("received an acknowledgement", 60):
                    g.fail("no DHCP lease")
                time.sleep(0.5)
                g.write("root\r")
                g.pump("Password: ", 10)
                g.write("root\r")
                if not g.pump("root@bramble:~# ", 20):
                    g.fail("root could not log in")
            else:
                g.login()
            prompt = time.time()
            body(g, r)
            if time.time() - prompt > 85:
                print(f"\nnote: round {name} took {time.time() - prompt:.0f} s at the prompt; the test kernel stops after 90 s")
            g.finish()
        finally:
            g.close()
        print(f"\n== round {name} passed in {time.time() - start:.0f} s")

    def repo(r):
        r.ok(f"pkg repo {url}/ {public}", ["Repository set."])
        r.ok("pkg update", [f"{len(PACKAGES)} packages (serial 100)"])

    def erlang(g, r):
        repo(r)
        r.ok("pkg install erlang", [f"Installed erlang {versions['erlang']}."], seconds=120)
        r.ok("erl -noshell -eval 'io:format(\"hello ~s~n\", [erlang:system_info(otp_release)]), halt().'", ["hello 28"])
        results.append("erl -noshell -eval ran and printed the OTP release")
        r.ok(f"cd /root && wget -q {url}/t.escript && wget -q {url}/m.erl")
        t, got = connect_when(g, "listening on 7000", fwd_erl, b"ping")
        r.ok(f"escript /root/t.escript 10.0.2.2 {url.rsplit(':', 1)[1]}",
             ["sha256 8F564AF39FAB12A40644275ED6AC20D772908228E9C667AD420DEE1A54264B47", f"crypto OpenSSL {versions['openssl']}", "tls ['tlsv1.3','tlsv1.2']",
              "200 OK / hello from the host", "accepted ping"], seconds=60)
        t.join(5)
        if got.get("reply") != b"ping-pong":
            g.fail(f"the host did not get ping-pong back from gen_tcp:accept: {got}")
        results.append("escript ran crypto:hash/2 against the static OpenSSL, started ssl (TLS 1.3 and 1.2), fetched a page from the host with gen_tcp:connect and answered the host through gen_tcp:listen/accept")
        r.ok("cd /root && erlc m.erl && erl -noshell -s m main -s init stop", ["erlc 5050"])
        results.append("erlc compiled a module that erl then ran")
        _, text = r.step("erl -noshell -eval 'io:format(\"~p~n\", [os:cmd(\"echo from-sh\")]), halt().'", 60)
        if "from-sh" not in text.replace("echo from-sh", ""):
            gaps.append("os:cmd/1 answers " + " ".join(text.strip().splitlines()[-1:]) + " because erl_child_setup runs /bin/sh -c 'exec ...' and the Bramble shell has no exec")

    def elixir(g, r):
        repo(r)
        r.ok("pkg install elixir", [f"Installed erlang {versions['erlang']}.", f"Installed elixir {versions['elixir']}."], seconds=120)
        r.ok("elixir -e 'IO.puts(\"elixir #{System.version()} on OTP #{System.otp_release()}\")'", [f"elixir {versions['elixir']} on OTP 28"], seconds=60)
        r.ok(f"cd /root && wget -q {url}/hello.ex && elixirc hello.ex && elixir -pa . -e 'Hello.hi()'", ["elixirc 55"], seconds=60)
        results.append("elixir -e ran, and elixirc compiled a module that elixir then ran")
        r.ok("mix new /root/demo", ["mix.exs", "Your Mix project was created successfully."], seconds=60)
        r.ok("cd /root/demo && mix compile", ["Generated demo app"], seconds=120)
        r.ok("cd /root/demo && mix test", ["2 passed (1 doctest, 1 test)"], seconds=120)
        results.append("mix new, mix compile and mix test worked inside Bramble")
        r.ok("iex -e 'IO.puts(:iex_ok); System.halt()'", ["\niex_ok"], seconds=60)
        results.append("iex started and ran an expression")
        got, text = r.step("cd /root && mix new rel", 60)
        if got != 0:
            gaps.append("mix new NAME with a relative NAME: " + " ".join(text.strip().splitlines()[1:2]) + " (chdir() checks the sandbox on the relative path before resolving it, so relative chdir fails with EACCES; mix new /abs/path works)")

    def pg_client(g, r):
        repo(r)
        r.ok("pkg install postgresql-client", [f"Installed postgresql-client {versions['postgresql-client']}."], seconds=120)
        r.ok("psql --version && pg_dump --version", [f"psql (PostgreSQL) {versions['postgresql-client']}", f"pg_dump (PostgreSQL) {versions['postgresql-client']}"])
        results.append("psql and pg_dump run")
        if not host.ok:
            gaps.append("no PostgreSQL on the host (set HOST_PG_BIN), so psql was not pointed at a server outside Bramble")
            return
        conn = f"host=10.0.2.2 port={host.port} user=bramble password={host.password} dbname=hostdb sslmode=require"
        r.ok(f"psql '{conn}' -tAc \"select said || ' / ' || (select version from pg_stat_ssl where pid = pg_backend_pid()) from greeting where id = 1\"", ["hello from the host / TLSv1.3"], seconds=60)
        r.ok(f"pg_dump '{conn}' -t greeting > /root/host.sql && grep -c 'and again' /root/host.sql", ["1"], seconds=60)
        results.append(f"psql and pg_dump in Bramble connected over TCP with TLS 1.3 to PostgreSQL {host.psql('show server_version').strip()} on the host")

    def pg_install(g, r):
        repo(r)
        r.ok("pkg install postgresql", [f"Installed postgresql-client {versions['postgresql-client']}.", f"Installed postgresql {versions['postgresql']}."], seconds=180)
        r.ok("postgres --version && initdb --version && pg_ctl --version && psql --version", [f"postgres (PostgreSQL) {versions['postgresql']}", f"psql (PostgreSQL) {versions['postgresql']}"])
        results.append("pkg install postgresql pulled in postgresql-client and kept both on the card")

    def pg_initdb(g, r):
        r.ok("printf 'pgsecret1\\npgsecret1\\n' | adduser pg", ["adduser: added pg"])
        r.ok(f"cd /home/pg && echo pgsecret > pw && wget -q {url}/single.sql && chmod 644 single.sql")
        r.ok("cd /home/pg && sudo -u pg initdb -D data -U pg --pwfile=pw -A trust --wal-segsize=1", ["Success. You can now start the database server"], seconds=120)
        results.append("initdb created a cluster as user pg (POSIX shared memory chosen)")
        r.ok("cd /home/pg && sudo -u pg postgres --single -D data postgres < single.sql", ['answer = "42"', "'dog':2 'run':1"], seconds=60)
        results.append("postgres --single ran a PL/pgSQL function and a Snowball stemmer, both linked in")

    def pg_run(g, r):
        r.ok("echo 'host all all 10.0.2.2/32 scram-sha-256' >> /home/pg/data/pg_hba.conf")
        t = threading.Thread(target=host_client, daemon=True)
        t.start()
        r.ok("cd /home/pg && sudo -u pg pgdrive.app data log 4 20", ["pgdrive: postmaster accepting connections", f"pgdrive: server {versions['postgresql']}, shared memory posix", "pgdrive: 100 rows from 4 concurrent clients", "psql sees 100 rows",
                                                                  "pgdrive: pg_dump over the Unix socket: ok", "pgdrive: TCP client 10.0.2.2", "pgdrive: passed"], seconds=90)
        t.join(5)
        results.append("the multi-user server ran in the foreground: 4 concurrent libpq clients, psql and pg_dump over the Unix socket, psql from the host over TCP with a password, then a clean shutdown")
        r.ok("tail -3 /home/pg/log", ["database system is shut down"])

    def host_client():
        if not host.ok:
            return
        end = time.time() + 60
        while time.time() < end:
            if b"pgdrive: waiting for a TCP client" in current["g"].out:
                env = dict(os.environ, PGPASSWORD="pgsecret", PGCONNECT_TIMEOUT="5")
                try:
                    p = subprocess.run([os.path.join(host.bin, "psql"), "-h", "127.0.0.1", "-p", str(fwd_pg), "-U", "pg", "-d", "postgres", "-c",
                                        "create table from_host as select host(inet_client_addr()) as addr"], env=env, capture_output=True, text=True, timeout=30)
                    current["host"] = f"status {p.returncode}: {(p.stdout + p.stderr).strip()}"
                except subprocess.TimeoutExpired:
                    current["host"] = "psql on the host did not finish in 30 s"
                return
            time.sleep(0.2)

    rounds = [("pg-install", pg_install), ("pg-initdb", pg_initdb), ("pg-run", pg_run)] if card else [("erlang", erlang), ("elixir", elixir), ("pg-client", pg_client)]
    try:
        only = os.environ.get("ROUNDS")
        for name, body in rounds:
            if only and name not in only.split(","):
                continue
            boot(name, body)
    finally:
        if "host" in current:
            print(f"\nhost psql over TCP: {current['host']}")
        httpd.shutdown()
        host.stop()
        shutil.rmtree(work, ignore_errors=True)
    print("\nPASS:\n- " + "\n- ".join(results))
    if gaps:
        print("\nNOT WORKING YET:\n- " + "\n- ".join(gaps))
    return 0


if __name__ == "__main__":
    sys.exit(main())
