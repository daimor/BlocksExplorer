'use strict';
const path = require('path');
const HtmlWebpackPlugin = require('html-webpack-plugin');

const db_host = process.env['DB_HOST'] || 'localhost';
const db_port = process.env['DB_PORT'] || 52773;

module.exports = {
  mode: 'development',
  entry: './js/main.js',
  devtool: 'source-map',
  output: {
    path: path.resolve(__dirname, 'build'),
    filename: '[name].bundle.js',
    chunkFilename: '[id].chunk.js',
    clean: true
  },
  module: {
    rules: [
      {
        test: /\.scss$/,
        use: ['style-loader', 'css-loader', 'sass-loader']
      }
    ]
  },
  optimization: {
    splitChunks: {
      chunks: 'all'
    }
  },
  plugins: [
    new HtmlWebpackPlugin({
      template: './index.html'
    })
  ],
  devServer: {
    allowedHosts: 'all',
    proxy: [
      {
        context: ['/rest'],
        target: `http://${db_host}:${db_port}/blocks`
      },
      {
        context: ['/websocket'],
        target: `ws://${db_host}:${db_port}/blocks`,
        changeOrigin: true,
        ws: true
      }
    ]
  }
};
