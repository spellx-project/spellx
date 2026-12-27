<!-- SPDX-License-Identifier: GPL-2.0-only -->

# RFC 0013: Lending handles

## Summary

A program can lend a handle in place of giving it away. It gets a second handle with which it takes
back what it has lent, and with it everything that was made from it. If the lender ends, this happens
by itself.

## Motivation

A handle that a program has passed on is out of its control. It can only end the other program. This
is too much when an application should lose the camera because its window is no longer visible, or a
folder because the user has changed their mind. It is also not enough: the other program may have
passed on the handle in the meantime.

## Breaking changes

None. The ABI gains a system call and an error.

## Design

`handle_lend(handle, rights)` returns two handles. The first one is the **lent** handle. It works like
the original, with the same rights or fewer. The second one is the **loan** and stays with the lender.

The loan is over when

- somebody ends it with `kill`, which needs the right KILL,
- or the last handle for it is closed. This is also what happens when the lender ends.

From then on, every use of the lent handle fails with `ERR_REVOKED`. This holds for all copies of it,
wherever they went, and for what the borrower has made from it:

| Made from a lent handle | After the loan |
|---|---|
| a duplicate, or a loan of the borrower | `ERR_REVOKED` |
| a partition, a directory or a file that was opened | `ERR_REVOKED` |
| a wait for a message, a signal or the end of a process | ends with `ERR_REVOKED` |
| mapped memory | disappears, and touching it is a fault |
| a memory object with a copy of a file | stays |
| a program that was started | goes on |

The last two are no access any more. Who has read a file knows what was in it.

Lending needs the right DUPLICATE, because the result is one more handle.

### Kernel

A loan is an object that keeps the original object alive and knows whether it is over. A lent handle
points to the loan and not to the original, so finding the object takes one step more, and only for lent
handles. Loans of loans form a chain of at most eight. What was opened through a loan remembers it.

A program that waits is in the list of the object, as before, and in that of the loan too. Ending the
loan wakes it.

To take back mapped memory, the kernel looks through the address spaces, but only if somebody has mapped
it through this loan.

## Alternatives

- **Taking back a handle from everybody who got it**, without preparing for it. The kernel would have to
  remember for each handle where it came from.
- **A program in between** that passes on each message and can stop. This works without the kernel, but it
  costs two switches for every message, and it cannot stand in for memory, files or events.
- **A loan that outlives its lender.** Nobody could end it any more. Whoever wants this passes on a
  duplicate.

## Drawbacks

- An operation of a disk or a file that has started goes on. It can still write into lent memory shortly
  after the end of the loan. A lender who wants to use the memory for something else has to take a new
  one.
- A borrower that uses mapped memory at the wrong moment is ended by the fault.

## Migration

None.

## Testing

In the selftest, a program lends every kind of object and tries it before and after the end of the loan:
through duplicates, further loans, messages, open files, rings, a blocked call and mapped memory. The
random programs lend and take back at random, and the test without memory covers the new call.

## Open questions

None.
