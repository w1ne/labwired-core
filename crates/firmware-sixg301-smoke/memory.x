/* SiMG301M104LIL (simg301m104lil.h): FLASH_NS_BASE 0x01000000, FLASH_SIZE
 * 0x003D0000; SRAM_NS_BASE 0x20000000, SRAM_SIZE 0x00080000. The first 256
 * bytes of SRAM are kept out of the linker's RAM so the smoke can publish its
 * result words at fixed addresses (0x20000000, 0x20000004). */
MEMORY
{
  FLASH : ORIGIN = 0x01000000, LENGTH = 0x003D0000
  RAM   : ORIGIN = 0x20000100, LENGTH = 0x0007FF00
}
