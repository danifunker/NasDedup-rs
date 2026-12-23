#!/usr/bin/env python3
"""Run a program as if the kernel had no seccomp filters, as Synology's has none (Linux, x86-64).

    sudo python3 scripts/without-seccomp.py PROGRAM [ARGUMENT...]

Every request for a filter fails with "invalid argument", in the program and all it starts,
which is what such a kernel answers. It is done with a filter, so this kernel needs them.
"""
import ctypes
import os
import struct
import sys

PRCTL, SECCOMP = 157, 317  # system calls
PR_SET_SECCOMP, PR_SET_NO_NEW_PRIVS = 22, 38
ALLOW, INVALID = 0x7FFF0000, 0x00050000 | 22
LOAD, EQUAL, RETURN = 0x20, 0x15, 0x06


def main():
    if len(sys.argv) < 2:
        sys.exit(__doc__)
    program = b"".join(struct.pack("HBBI", *op) for op in [
        (LOAD, 0, 0, 0),
        (EQUAL, 4, 0, SECCOMP),
        (EQUAL, 0, 2, PRCTL),
        (LOAD, 0, 0, 16),
        (EQUAL, 1, 0, PR_SET_SECCOMP),
        (RETURN, 0, 0, ALLOW),
        (RETURN, 0, 0, INVALID),
    ])
    code = ctypes.create_string_buffer(program, len(program))

    class Program(ctypes.Structure):
        _fields_ = [("length", ctypes.c_ushort), ("filter", ctypes.c_void_p)]

    libc = ctypes.CDLL(None, use_errno=True)
    held = Program(len(program) // 8, ctypes.addressof(code))
    # Without it only an administrator may; the container sets it too.
    libc.prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0)
    if libc.prctl(PR_SET_SECCOMP, 2, ctypes.byref(held), 0, 0) != 0:
        sys.exit(f"error: no filter: {os.strerror(ctypes.get_errno())}")
    os.environ["NASDEDUP_NO_SECCOMP"] = "1"
    os.execvp(sys.argv[1], sys.argv[1:])


if __name__ == "__main__":
    main()
