import SwiftUI

struct SessionView: View {
    @ObservedObject var viewModel: SessionViewModel

    var body: some View {
        ZStack {
            Color.black.ignoresSafeArea()

            if viewModel.secondScreen != nil {
                SecondScreenView(viewModel: viewModel)
            } else {
                RemoteDisplayRepresentable(viewModel: viewModel)
                    .ignoresSafeArea()

                SessionControlsOverlay(viewModel: viewModel)
            }
        }
        .statusBarHidden(true)
        .persistentSystemOverlays(.hidden)
        .sheet(isPresented: $viewModel.showRemoteFilesSheet) {
            RemoteFilesSheetView(viewModel: viewModel)
        }
        .sheet(isPresented: $viewModel.showDocumentPicker) {
            DocumentPicker { urls in
                viewModel.sendPickedFileURLs(urls)
            }
        }
    }
}
