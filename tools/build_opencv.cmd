@echo off
rem 为 ArcRadar 构建一份精简的静态 OpenCV 4.14（x64、MSVC、静态 CRT）。
rem 用法: build_opencv.cmd <源码目录> <安装目录> <构建目录>
rem   例: tools\build_opencv.cmd .toolchain\src\opencv .toolchain\opencv .toolchain\build
rem 依赖: MSVC Build Tools 2022（VC++ 工具与 CMake 组件）、Windows 11 SDK 26100、NASM。
rem 安装目录要与 src\.cargo\config.toml 里的 OPENCV_INCLUDE_PATHS / OPENCV_LINK_PATHS 一致
rem （默认就是 <仓库根>\.toolchain\opencv）。
setlocal
set "SRC=%~1"
set "INSTALL=%~2"
set "BUILD=%~3"
rem vcvars 不会动这几个变量；调用方环境里残留的 CC/CXX/INCLUDE 会把 CMake 指到错误的工具链上。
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
