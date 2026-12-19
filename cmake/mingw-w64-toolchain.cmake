set(CMAKE_SYSTEM_NAME Windows)
set(CMAKE_SYSTEM_PROCESSOR x86_64)
set(OPENSSL_NO_ASM YES CACHE BOOL "Disable BoringSSL assembly" FORCE)

if(NOT CMAKE_C_COMPILER)
  set(CMAKE_C_COMPILER   x86_64-w64-mingw32-gcc)
  set(CMAKE_CXX_COMPILER x86_64-w64-mingw32-g++)
  set(CMAKE_RC_COMPILER  x86_64-w64-mingw32-windres)
endif()
