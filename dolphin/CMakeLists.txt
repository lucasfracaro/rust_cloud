# Dolphin plugins for rust_cloud: state icons on files (overlay) and the
# "Keep on this device" / "Free up space" menu entries. Small on purpose: the
# service does the work, these only read and write the folder's attributes.
cmake_minimum_required(VERSION 3.22)
project(rust_cloud_dolphin LANGUAGES CXX)

set(CMAKE_CXX_STANDARD 20)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
set(CMAKE_AUTOMOC ON)

find_package(Qt6 6.6 REQUIRED COMPONENTS Core Gui Widgets DBus Concurrent)
find_package(KF6CoreAddons 6.0 REQUIRED)
find_package(KF6KIO 6.0 REQUIRED)

# Where Qt plugins and icons go; a user install points these at ~/.local.
set(PLUGIN_DIR "${CMAKE_INSTALL_PREFIX}/lib/qt6/plugins" CACHE PATH "Qt plugin folder")
set(ICON_DIR "${CMAKE_INSTALL_PREFIX}/share/icons/hicolor/scalable/emblems" CACHE PATH "Emblem icon folder")

add_library(rust_cloud_common STATIC cloudfs.cpp)
set_target_properties(rust_cloud_common PROPERTIES POSITION_INDEPENDENT_CODE ON)
target_link_libraries(rust_cloud_common PUBLIC Qt6::Core)

add_library(rust_cloud_overlay MODULE overlay.cpp)
target_link_libraries(rust_cloud_overlay PRIVATE rust_cloud_common KF6::KIOCore Qt6::DBus Qt6::Concurrent)

add_library(rust_cloud_actions MODULE actions.cpp)
target_link_libraries(rust_cloud_actions PRIVATE rust_cloud_common KF6::KIOWidgets Qt6::Widgets Qt6::Concurrent)

set_target_properties(rust_cloud_overlay rust_cloud_actions PROPERTIES PREFIX "")

install(TARGETS rust_cloud_overlay DESTINATION "${PLUGIN_DIR}/kf6/overlayicon")
install(TARGETS rust_cloud_actions DESTINATION "${PLUGIN_DIR}/kf6/kfileitemaction")
install(DIRECTORY icons/ DESTINATION "${ICON_DIR}" FILES_MATCHING PATTERN "*.svg")
