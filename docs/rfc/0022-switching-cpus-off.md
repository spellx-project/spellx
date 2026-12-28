<!-- SPDX-License-Identifier: GPL-2.0-only -->

# RFC 0022: Switching CPUs off

## Summary

A program with the right handle chooses which CPUs are in use. The kernel switches the others off and moves
everything that they did.

## Motivation

A CPU that sleeps still needs some power, and a cluster can only go off as a whole. With the screen dark, one slow
CPU is enough for a phone. A device that gets too hot needs a way to stop its fast CPUs. And for a
measurement it helps to have a machine with exactly two of them.

When this is worth it depends on the device and on what it is used for, so the decision belongs into a program.
The kernel only has to be able to do it at any moment, without anybody losing work.

## Breaking changes

`init` gets one handle more, at place 5. The terminal moves to place 6.

`cpu_info` also knows CPUs that are off. The second result of `thread_cpus` contains only those in use.

## Design

| Number | Name | Arguments | Needs | Returns |
|---|---|---|---|---|
| 37 | `cpus_use` | `cpus`, `set`: a bit for each CPU | WRITE | which were in use before, which are now |

`cpus` is a handle for an object of the new type `Cpus`. There is only one, and the kernel gives it to `init` with
WRITE, DUPLICATE and TRANSFER. `init` can pass it on to a service that saves power, or lend it.

The set replaces the last one. Bits for CPUs that do not exist do no harm. The first CPU always stays on, and the
result says so.

The call returns as soon as the choice counts for programs. The CPUs follow within a few milliseconds. Whoever
changes the set again before that needs not wait: only the last choice matters.

### What happens to threads

They go on elsewhere, and nobody is told. A thread that allows only CPUs that are off runs on the first one until
one of its own is back. This answers the open question of [RFC 0021](0021-choosing-cpus.md).

Reserved time is a promise. If it does not fit on the CPUs that stay, `cpus_use` fails with `ERR_NO_SPACE` and all
of them stay on. A CPU that the thread does not allow is no place for its time either.

### How a CPU goes

1. From the moment of the choice, nobody puts a thread into its queue any more. An interrupt tells the CPU.
2. It gives the threads in its queue to others, and the running one gives way like at the end of a time slice.
3. It finishes the task of the kernel that it is in the middle of, up to the next `await`.
4. With interrupts masked, it wakes everybody who sleeps on its timer, sends the interrupts of devices to the first
   CPU, leaves its tasks to it, and asks the firmware to switch it off, with `CPU_OFF` or `hart_stop`.

If the firmware refuses, the CPU stays in use, and a warning says so.

A task keeps its number and with it its place in the queue of the CPU where it was started, because everybody
who may wake it knows this place. While that CPU is off, the first one serves its queue. So tasks do not
notice either, and there is nothing to move back later.

### How a CPU comes back

A task on the first CPU waits until the firmware says that the CPU is off, and starts it like at boot. The CPU then
finds its old queues and stacks and takes its tasks back. If the firmware does not support `AFFINITY_INFO`, as
PSCI 0.1 does not, the task asks `CPU_ON` instead and repeats it while firmware answers `ALREADY_ON`, within the
same five seconds. It does not write the parameter record again while the old CPU may still be on its stack.
If the CPU does not come within five seconds, it counts as not chosen, and an error says so. The error names
the step that timed out and gives the raw affinity answer and the stage of the CPU.

A task can be woken on its own CPU while the first one is still in the middle of it. The slot of the task remembers
this, and it runs once more.

## Alternatives

- **The kernel decides**, for example when there was little to do for a while. It does not know whether the screen
  is dark or how warm the device is. A program can also be replaced.
- **One call for each CPU.** Going from one state to another would take several calls, and somebody could see the
  states in between.
- **Moving tasks to the queue of another CPU.** Every waker in every driver would point to the wrong place.
- **An error for a thread whose CPUs are all off**, or stopping it. Whoever switches CPUs off does not know the
  thread and cannot react to that.
- **Switching off the first CPU too.** Some firmware cannot do it, and somebody has to serve the tasks. Another CPU
  could take over, but no device needs this so far.

## Drawbacks

- The interrupts of a disk stay at the first CPU until its driver waits for the next one.
- A CPU in the middle of a long computation of the kernel goes only when that is done.
- Nobody uses this by itself yet. Whether it saves more than letting CPUs sleep has to be measured on a device.

## Migration

`init` reads the terminal from place 6.

## Testing

- On the host: a task whose waker comes from another CPU, and the lists of the timers.
- In the selftest, CPUs go and come at random while programs use threads, disks and files. After each choice, the
  firmware has to confirm it, and a task on every CPU has to go on counting. Some choices are replaced at once.
- A program checks the errors, reserved time, and threads that change their CPUs meanwhile.
- `cpus off 2` in the prompt on the serial port.

## Open questions

- Letting a CPU sleep more deeply without switching it off, with `CPU_SUSPEND`. It has a separate item in the plan.
