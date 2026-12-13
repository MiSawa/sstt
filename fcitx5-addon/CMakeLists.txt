cmake_minimum_required(VERSION 3.21)
project(sstt VERSION 0.1.0 LANGUAGES C CXX)

find_package(ECM REQUIRED NO_MODULE)
list(APPEND CMAKE_MODULE_PATH ${ECM_MODULE_PATH})
find_package(Fcitx5Core REQUIRED)
find_package(Fcitx5ModuleDBus REQUIRED)
find_package(Fcitx5ModuleXCB REQUIRED)
find_package(XCB REQUIRED COMPONENTS XCB)
find_package(Wayland REQUIRED COMPONENTS Client)
find_package(WaylandScanner REQUIRED)
find_package(WaylandProtocols 1.39 REQUIRED)
include(GNUInstallDirs)

set(CMAKE_CXX_STANDARD 20)
set(CMAKE_CXX_STANDARD_REQUIRED ON)

add_library(sstt MODULE sstt.cpp)
ecm_add_wayland_client_protocol(sstt
  PROTOCOL ${WaylandProtocols_DATADIR}/staging/ext-data-control/ext-data-control-v1.xml
  BASENAME ext-data-control-v1
  PRIVATE_CODE)
target_include_directories(sstt PRIVATE ${CMAKE_CURRENT_BINARY_DIR})
set_target_properties(sstt PROPERTIES PREFIX "" OUTPUT_NAME sstt)
target_link_libraries(sstt PRIVATE Fcitx5::Core Fcitx5::Module::DBus Fcitx5::Module::XCB XCB::XCB Wayland::Client)

configure_file(sstt.conf.in sstt.conf @ONLY)

set(FCITX_ADDON_DIR ${CMAKE_BINARY_DIR}/stage/lib/fcitx5)
set(FCITX_CONF_DIR ${CMAKE_BINARY_DIR}/stage/share/fcitx5/addon)
add_custom_command(TARGET sstt POST_BUILD
  COMMAND ${CMAKE_COMMAND} -E make_directory ${FCITX_ADDON_DIR} ${FCITX_CONF_DIR}
  COMMAND ${CMAKE_COMMAND} -E copy $<TARGET_FILE:sstt> ${FCITX_ADDON_DIR}/
  COMMAND ${CMAKE_COMMAND} -E copy ${CMAKE_CURRENT_BINARY_DIR}/sstt.conf ${FCITX_CONF_DIR}/)

install(TARGETS sstt DESTINATION ${CMAKE_INSTALL_LIBDIR}/fcitx5)
install(FILES ${CMAKE_CURRENT_BINARY_DIR}/sstt.conf DESTINATION ${CMAKE_INSTALL_DATADIR}/fcitx5/addon)
