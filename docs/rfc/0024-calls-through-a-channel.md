<!-- SPDX-License-Identifier: GPL-2.0-only -->

# RFC 0024: Calls through a channel

## Summary

One system call sends a message and waits for the next one on the same channel. The program that gets the message
runs at once on this CPU, for the rest of the time slice.

## Motivation

Most messages are questions: a program asks a service and can do nothing until the answer is there. Today, this
takes two system calls on each side. The first one wakes the service, often on another CPU, which has to be
interrupted or even woken up from its sleep for this. Meanwhile, the CPU of the caller has nothing to do. With the
answer, the same happens in the other direction.

Drivers, file systems for foreign disks and the compositor will be such services. What a question costs decides how
finely they can be divided.

## Breaking changes

None.

## Design

| Number | Name | Arguments | Needs | Returns |
|---|---|---|---|---|
| 43 | `channel_call` | `channel`, `call` | READ, WRITE | like `channel_read` |

`call` points to eight numbers of 64 bits: the four arguments of `channel_write` after the channel, and then those of
`channel_read`.

The call does what both would do one after the other. All addresses are checked before the message is sent. After
an error, the second result is 1 if the message was sent, and 0 if not. Only then may the caller send it again.

A service that answers the last question and waits for the next one does the same thing from the other end, so it uses
the same call.

Messages do not name the question that they answer. The next message counts, whatever it is. If several threads want
to ask at the same time, each one needs a channel of its own. This was so before.

### Handing over the CPU

If no message waits yet, the caller is about to sleep. Then the thread that its message wakes goes into the queue of
this CPU, and is the next one to run, if

- it may run here, its last CPU has let go of it, and this one is fast enough for it,
- it is at least as urgent as the caller,
- neither of them runs in time that it has reserved.

Otherwise everything goes as with `channel_write`.

It gets only what is left of the time slice, and so does whoever it calls. When the slice ends, the queue decides. So
two programs that call each other all the time get no more than others that wait for the same CPU. The time counts for
the thread that has used it, and for its group.

## Alternatives

- **Always handing over with `channel_write`.** The kernel does not know that the caller will wait. If it goes on
  instead, the other one could already run on another CPU.
- **Copying the message directly** from one program to the other, without the queue. It saves one copy of at most 256
  bytes, and needs a second way for everything that the queue already does right, such as handles and limits. It can
  be added later without changing the interface.
- **Numbers for questions and answers in the kernel.** Then one channel could have many callers. The generated code for
  interfaces can do this in the message, where it is needed.
- **A new object only for calls**, like the endpoints of L4. Everybody would have to learn a second kind of
  channel.

## Drawbacks

- The service moves to the CPU of whoever asks and leaves its caches behind. With many callers on several CPUs, it
  moves often. If it does not want this, it limits its CPUs with `thread_cpus`.
- A caller with a high priority does not lend it to the service yet.

## Migration

None. The runtime uses the call for all generated interfaces.

## Testing

- In the selftest, a program calls another one with and without handles, and with everything that can be wrong. The
  end of the other program, of a loan and of the caller come while it waits.
- Two programs that call each other share a CPU with one that computes, which has to get its part.
- The test without memory and the random programs use the call. `call_ns` in the measurements shows the time next to
  that for two calls. In QEMU they are the same, because switching between programs costs far more there than
  everything else. What it saves has to be measured on a device.

## Open questions

- Lending the priority of the caller until the answer comes, also to threads of other programs.
