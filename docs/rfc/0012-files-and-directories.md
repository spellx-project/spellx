<!-- SPDX-License-Identifier: GPL-2.0-only -->

# RFC 0012: Files and directories

## Summary

A program that has a partition can open the file system on it and gets a handle for its root
directory. From a directory, it opens the files and directories below. A handle for a directory is
the right to reach what is inside and nothing else.

## Motivation

The kernel reads EROFS, but only for itself. Programs come from the initramfs, which stays in memory
as a whole and which nothing can replace while the system runs. A system image, applications and
their data need files that programs can open.

## Breaking changes

None. The ABI gains two kinds of handles and five ring operations. The field `reserved` of a result is
now called `kind` and says what a new handle means.

## Design

### Names

There is no global tree, no working directory and no mount table. A path always starts at a directory
that the program has a handle for, and it only goes down: `.` and `..` do not exist. So a program that
gets the directory `applications/editor` cannot name anything outside, however it writes the path.

What other systems do by mounting, a program does by passing on a handle. `init` opens the system image
and gives each program the directories that it needs.

A path has at most 1024 bytes and separates names with `/`. More than one `/` counts as one. The kernel
does not follow symbolic links, because a link could lead out of the directory that a program was given.
A library can read the link and decide.

### Handles

| Handle | Rights |
|---|---|
| directory | READ to open and list what is inside, EXECUTE for files that can be started |
| file | READ to read and load, EXECUTE to load and start |

Both can also have DUPLICATE and TRANSFER. A new handle has the rights that the program asks for, and
never more than the handle it was opened from. For this, partitions get the right EXECUTE too. Without
it, whoever can write to a partition could bring any program into the system.

The owner and the permissions that EROFS stores for each file have no meaning here.

### Operations

Everything here may have to wait for a disk, so it goes through a ring.

| Operation | Result |
|---|---|
| `FILE_SYSTEM_OPEN` | the root directory of the file system on a partition |
| `OPEN` | a file or a directory below a directory, and the size of the file |
| `FILE_READ` | bytes of a file, in a memory object |
| `FILE_LOAD` | a new memory object with the whole file |
| `DIRECTORY_READ` | names and kinds, in a memory object |

`FILE_SYSTEM_OPEN` can take the root of a hash tree (RFC 0006). Then every block is checked when it is
read, and a wrong one is `ERR_DEVICE`.

`FILE_LOAD` is there for programs. `spawn` needs a memory object that nobody can write to, and a program
cannot make one by itself, because it has to be able to write into its own.

`DIRECTORY_READ` writes as many entries as have room. Each contains a number with which the next
operation goes on behind it.

An operation cannot be cancelled, like those on partitions.

### Kernel

Four normal tasks on every CPU work on these operations. They decompress and compute hashes, which takes
long enough that they have to take turns with programs. Urgent tasks still finish the requests of the
disk.

A handle keeps the node of the file, which never changes in a read-only file system. The kernel reads
into memory of its own first and copies from there, because a program could change the data between the
check and the use.

The group of the program pays for each handle, for the memory of a loaded file, for the paths that wait
and for the part of a hash tree that the kernel keeps in memory.

## Alternatives

- **Paths from a common root**, as in Unix. Programs could name files that nobody gave them, and the
  kernel would need users or namespaces to stop them.
- **System calls that block.** Each file that is read would stop the whole program. A library can offer
  such functions on top of a ring.
- **A process for every file system.** This is the plan for media from elsewhere, see RFC 0006. The
  same operations can then become messages, but the system image is trusted and read all the time.
- **Mapping files into memory.** This needs a cache of pages and faults that wait for a disk. It can come
  later without a change to what is here.

## Drawbacks

- Without a cache, reading the same file twice reads the disk twice. The kernel has one now, see
  [Architecture](../ARCHITECTURE.md#storage).
- The time that the kernel needs to decompress and check does not count for the group that caused it, and
  a program with many long operations makes others wait for theirs.
- `FILE_LOAD` and `spawn` hold the program in memory twice for a moment.
- Loading a library that several programs share takes memory for each of them.

## Migration

None.

## Testing

In the selftest, a program opens images with and without compression and with a hash tree, compares files
with those of the initramfs, lists a directory with 300 entries in small pieces, and starts a program
from the disk. It tries paths that lead outside, handles without rights, positions behind the end, and a
wrong root. The random rings contain these operations too.

## Open questions

- Files that can be written come with the file system for data, which has an RFC of its own.
- Whether a directory can be put together from several file systems, for example for libraries that an
  application brings along.
