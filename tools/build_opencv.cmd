@echo off
rem Build a trimmed static OpenCV 4.14 for ArcRadar (x64, MSVC, static CRT).
rem Usage: build_opencv.cmd <source dir> <install dir> <build dir>
rem   e.g. tools\build_opencv.cmd .toolchain\src\opencv .toolchain\opencv .toolchain\build
rem Needs: MSVC Build Tools 2022 (VC++ tools and CMake), Windows 11 SDK 26100, NASM.
rem The install dir must match OPENCV_INCLUDE_PATHS / OPENCV_LINK_PATHS in
rem src\.cargo\config.toml (default: <repo root>\.toolchain\opencv).
rem
rem Keep this file pure ASCII. cmd.exe re-seeks the batch file by byte offset after
rem a `call`, so any multi-byte UTF-8 before the call below makes it resume mid-line
rem and fail with "The syntax of the command is incorrect".
setlocal
set "SRC=%~1"
set "INSTALL=%~2"
set "BUILD=%~3"
rem vcvars does not touch these; leftovers in the caller's environment would point
rem CMake at the wrong toolchain.
set "CC="
set "CXX="
set "INCLUDE="
set "LIB="
set "LIBPATH="
call "C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Auxiliary\Build\vcvars64.bat" >nul || exit /b 1
where nasm >nul 2>&1 || set "PATH=C:\Program Files\NASM;%PATH%"
if not exist "%BUILD%" mkdir "%BUILD%"
cmake -S "%SRC%" -B "%BUILD%" -G Ninja ^
  -DCMAKE_BUILD_TYPE=Release ^
  -DCMAKE_INSTALL_PREFIX="%INSTALL%" ^
  -DBUILD_SHARED_LIBS=OFF ^
  -DBUILD_LIST=core,imgproc,imgcodecs,features2d,flann,calib3d,video ^
  -DBUILD_opencv_apps=OFF -DBUILD_opencv_java=OFF -DBUILD_opencv_js=OFF ^
  -DBUILD_opencv_python2=OFF -DBUILD_opencv_python3=OFF ^
  -DBUILD_TESTS=OFF -DBUILD_PERF_TESTS=OFF -DBUILD_EXAMPLES=OFF -DBUILD_DOCS=OFF ^
  -DBUILD_ITT=OFF -DBUILD_WITH_DEBUG_INFO=OFF ^
  -DWITH_IPP=OFF -DWITH_OPENCL=OFF -DWITH_OPENMP=OFF -DWITH_TBB=OFF -DWITH_PTHREADS_PF=OFF ^
  -DWITH_EIGEN=OFF -DWITH_LAPACK=OFF -DWITH_QUIRC=OFF -DWITH_FFMPEG=OFF -DWITH_MSMF=OFF -DWITH_DIRECTX=OFF ^
  -DWITH_GTK=OFF -DWITH_QT=OFF -DWITH_WIN32UI=OFF -DWITH_OPENEXR=OFF -DWITH_JASPER=OFF -DWITH_OPENJPEG=OFF -DWITH_AVIF=OFF ^
  -DWITH_PROTOBUF=OFF -DWITH_OPENVX=OFF -DWITH_VTK=OFF -DWITH_OBSENSOR=OFF -DWITH_TIMVX=OFF -DWITH_FLATBUFFERS=OFF ^
  -DBUILD_JPEG=ON -DBUILD_PNG=ON -DBUILD_TIFF=ON -DBUILD_WEBP=ON -DBUILD_ZLIB=ON ^
  -DCMAKE_MSVC_RUNTIME_LIBRARY=MultiThreaded ^
  || exit /b 1
cmake --build "%BUILD%" --parallel || exit /b 1
cmake --install "%BUILD%" || exit /b 1
echo BUILD_OPENCV_OK
