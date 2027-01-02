"""Many threads that wait for one lock, and waits of no time at all.

A release keeps a contended lock for a thread that has waited long for it,
but not at every use: threads that hand a lock over each time have to switch
each time, and fifty workers on a queue took turns at every item.
"""

import queue
import threading
import time
from concurrent.futures import ThreadPoolExecutor


def many_workers(workers, items):
    jobs = queue.Queue()
    done = queue.Queue()

    def work():
        while (x := jobs.get()) is not None:
            done.put(x)

    threads = [threading.Thread(target=work) for _ in range(workers)]
    for t in threads:
        t.start()
    for i in range(items):
        jobs.put(i)
    got = sorted(done.get() for _ in range(items))
    for t in threads:
        jobs.put(None)
    for t in threads:
        t.join()
    assert got == list(range(items))
    assert done.empty() and jobs.empty()


many_workers(50, 3000)
many_workers(3, 3000)


def counting(lock, workers, rounds):
    # Every thread gets the lock as often as it asks, and no two at once.
    count = [0]
    inside = [0]

    def work():
        for _ in range(rounds):
            with lock:
                inside[0] += 1
                assert inside[0] == 1
                count[0] += 1
                inside[0] -= 1

    threads = [threading.Thread(target=work) for _ in range(workers)]
    for t in threads:
        t.start()
    for t in threads:
        t.join()
    assert count[0] == workers * rounds


for make in threading.Lock, threading.RLock, lambda: threading.Semaphore(1):
    counting(make(), 20, 500)


def slow_holder(lock):
    # Several that wait longer than a turn, each of which gets the lock.
    order = []

    def work(i):
        with lock:
            order.append(i)
            time.sleep(0.002)

    with lock:
        threads = [threading.Thread(target=work, args=(i,)) for i in range(8)]
        for t in threads:
            t.start()
        time.sleep(0.03)
        assert order == []
    for t in threads:
        t.join()
    assert sorted(order) == list(range(8))
    # Free for anyone again.
    assert lock.acquire(blocking=False)
    lock.release()


slow_holder(threading.Lock())
slow_holder(threading.RLock())


def gives_up(lock):
    # Waiters that run out of time leave nothing behind.
    late = []

    def work():
        late.append(lock.acquire(timeout=0.02))

    lock.acquire()
    threads = [threading.Thread(target=work) for _ in range(5)]
    for t in threads:
        t.start()
    for t in threads:
        t.join()
    assert late == [False] * 5
    lock.release()
    assert lock.acquire(timeout=5)
    lock.release()


gives_up(threading.Lock())
gives_up(threading.RLock())


# Waits of no time.
s = threading.Semaphore(1)
assert s.acquire(timeout=0) is True
assert s.acquire(timeout=0) is False
assert s.acquire(timeout=-1) is False
assert s.acquire(blocking=False) is False
assert s.acquire(timeout=0.001) is False
s.release()
assert s.acquire(timeout=0) is True
try:
    s.acquire(blocking=False, timeout=0)
except ValueError:
    pass
else:
    raise AssertionError("a timeout of an acquire that doesn't block")
try:
    s.acquire(timeout="1")
except TypeError:
    pass
else:
    raise AssertionError("a timeout that isn't a number")

e = threading.Event()
assert e.wait(0) is False
assert e.wait(-1) is False
assert e.wait(0.001) is False
e.set()
assert e.wait(0) is True
assert e.wait() is True
e.clear()
threading.Timer(0.01, e.set).start()
while not e.wait(0):
    pass


# An executor whose results come back one at a time.
with ThreadPoolExecutor(1) as pool:
    for i in range(500):
        assert pool.submit(pow, i, 2).result() == i * i
