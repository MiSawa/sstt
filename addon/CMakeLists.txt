cmake_minimum_required(VERSION 3.21)
project(sstt-probe VERSION 0.1.0 LANGUAGES CXX)

find_package(ECM REQUIRED NO_MODULE)
list(APPEND CMAKE_MODULE_PATH ${ECM_MODULE_PATH})
find_package(Fcitx5Core REQUIRED)
include(FeatureSummary)
include(GNUInstallDirs)
include(ECMUninstallTarget OPTIONAL)

set(CMAKE_CXX_STANDARD 20)
set(CMAKE_CXX_STANDARD_REQUIRED ON)

add_library(sstt-probe MODULE probe.cpp)
set_target_properties(sstt-probe PROPERTIES PREFIX "" OUTPUT_NAME sstt-probe)
target_link_libraries(sstt-probe PRIVATE Fcitx5::Core)

configure_file(sstt-probe.conf.in sstt-probe.conf @ONLY)

set(FCITX_ADDON_DIR ${CMAKE_BINARY_DIR}/stage/lib/fcitx5)
set(FCITX_CONF_DIR ${CMAKE_BINARY_DIR}/stage/share/fcitx5/addon)
add_custom_command(TARGET sstt-probe POST_BUILD
  COMMAND ${CMAKE_COMMAND} -E make_directory ${FCITX_ADDON_DIR} ${FCITX_CONF_DIR}
  COMMAND ${CMAKE_COMMAND} -E copy $<TARGET_FILE:sstt-probe> ${FCITX_ADDON_DIR}/
  COMMAND ${CMAKE_COMMAND} -E copy ${CMAKE_CURRENT_BINARY_DIR}/sstt-probe.conf ${FCITX_CONF_DIR}/)

install(TARGETS sstt-probe DESTINATION ${CMAKE_INSTALL_LIBDIR}/fcitx5)
install(FILES ${CMAKE_CURRENT_BINARY_DIR}/sstt-probe.conf DESTINATION ${CMAKE_INSTALL_DATADIR}/fcitx5/addon)
