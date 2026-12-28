#pragma once
// Types of the C library that libnx expects.
typedef unsigned _LOCK_T;
typedef struct { unsigned lock, tag, counter; } _LOCK_RECURSIVE_T;
typedef unsigned _COND_T;
