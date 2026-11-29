import os, uuid, time, sys
d = sys.argv[1]; p = os.path.join(d, "tasks.yaml")
def key(): s = os.stat(p); return (s.st_dev, s.st_ino, s.st_size, s.st_mtime_ns, s.st_ctime_ns)
def atomic(content):
    t = os.path.join(d, ".tasks.yaml.%s.tmp" % uuid.uuid4())
    fd = os.open(t, os.O_WRONLY|os.O_CREAT|os.O_EXCL, 0o600); os.write(fd, content); os.fsync(fd); os.close(fd)
    os.rename(t, p)
def inplace(content):
    fd = os.open(p, os.O_WRONLY|os.O_TRUNC); os.write(fd, content); os.close(fd)
atomic(b"a"*1000)
# 1) rename writes, same size, back to back
N=2000; same_ino=0; same_mtime=0; same_full=0; inos=set()
prev = key()
for i in range(N):
    atomic((b"a" if i%2 else b"b")*1000)
    k = key(); inos.add(k[1])
    same_ino += k[1]==prev[1]; same_mtime += k[3]==prev[3]; same_full += (k[1:]==prev[1:])
    prev = k
print("rename: writes=%d same_ino=%d same_mtime_ns=%d identical_key=%d distinct_inodes=%d" % (N, same_ino, same_mtime, same_full, len(inos)))
# 2) in-place writes, same size
same_mtime=0; same_full=0; prev=key()
for i in range(N):
    inplace((b"a" if i%2 else b"b")*1000)
    k=key(); same_mtime += k[3]==prev[3]; same_full += (k[1:]==prev[1:]); prev=k
print("inplace: writes=%d same_mtime_ns=%d identical_key=%d" % (N, same_mtime, same_full))
# mtime resolution: distinct low digits
ms=set()
for i in range(200):
    inplace(b"x"*10); ms.add(os.stat(p).st_mtime_ns % 1000)
print("mtime_ns%1000 distinct values:", len(ms))
