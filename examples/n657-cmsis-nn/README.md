# STM32N657 CPU inference

Run two signed int8 fully connected layers on the Cortex-M55 using DSP
instructions with MVE disabled. This stand-alone ELF starts at the N657
vector offset. It does not use a boot ROM, external flash or Neural-ART.

Use GNU Arm Embedded GCC 13.2.1 and an external checkout of
[CMSIS-NN](https://github.com/ARM-software/CMSIS-NN/tree/8101bfde2fe575a45ace782150fa98930239de0b)
(Apache-2.0). Run from this directory.

```sh
make CMSIS_NN=/path/to/CMSIS-NN
labwired test --script test.yaml
```

For each weight row, compute the signed dot product with the input,
add one and take the floor after division by two. Clamp negative results
to zero in the first layer. The hidden vector is [0, 7, 15, 12] and
the output is [22, 8, -3, -5]. The test reads both vectors as little-endian
words and checks a separate completion marker.
