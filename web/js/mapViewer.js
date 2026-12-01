var $ = require('jquery');

$.expr[':'].textEquals = $.expr.createPseudo(function(arg) {
  return function(elem) {
    return elem.textContent === arg;
  };
});

var MapViewer = function(app, container) {
  var self = this;

  // Databases with more blocks than this are drawn grouped: one cell stands for several blocks.
  this.maxCells = 60000;
  this.group = 1;
  this.pending = false;
  this.progressBlock = $('#map .mapProgress');

  this.maxCellSize = 15;
  this.minCellSize = 8;
  this.cellSize = 0;
  this.cols = 0;

  this.app = app;
  this.canvas = $(container).get(0);
  this.canvasWidth = $(this.canvas).width();
  this.context = null;
  this.colors = [];
  this.globals = [];
  this.canvases = [];
  this.legend = [];

  this.legendBlock = $('.mapWrapper .mapLegend');

  this.init();
  return this;
};

MapViewer.prototype.init = function() {
  var self = this;

  this.context = this.canvas.getContext('2d');

  $(this.canvas).on('mouseout', function(event) {
    self.app.blockInfo.empty();
  });

  const findGLobal = (x, y) => {
    for (let globalName in self.canvases) {
      if (self.canvases.hasOwnProperty(globalName)) {
        let canvas = self.canvases[globalName];
        let context = canvas.getContext('2d');
        let p = context.getImageData(x - 1, y - 1, 2, 2).data.reduce((t, n) => t + n, 0);

        if (p > 0) {
          return globalName;
        }
      }
    }
    return '';
  };

  $(this.canvas).on('mousemove', function(event) {
    var x = event.offsetX;
    var y = event.offsetY;

    var canvasWidth = $(self.canvas).width();
    var cellSize = canvasWidth / self.cols;
    var block = (Math.ceil(y / cellSize) - 1) * self.cols + Math.ceil(x / cellSize);
    var globalName = findGLobal(x, y);

    if (self.group > 1) {
      var from = (block - 1) * self.group + 1;
      self.app.blockInfo.text(`Blocks ${from} - ${from + self.group - 1} - ${globalName}`);
    } else {
      self.app.blockInfo.text(`Block # ${block} - ${globalName}`);
    }
  });

  const highlightGlobal = globalName => {
    $('ul.mapLegend>li.Active').removeClass('Active');
    $('#map canvas.Active').removeClass('Active');
    $(`ul.mapLegend>li:textEquals('${globalName}')`).addClass('Active');
    var canvas = self.canvases[globalName];
    if (canvas) {
      $(canvas).addClass('Active');
    }
  };

  $('ul.mapLegend').on('click', function(event) {
    var target = $(event.target).closest('ul.mapLegend>li');
    if (target.length === 1) {
      var globalName = target.text();
      highlightGlobal(globalName);
    }
  });

  $('#map .mask+canvas').on('click', function() {
    if ($('#map canvas.Active').length > 0) {
      $('#map canvas.Active').removeClass('Active');
      $('ul.mapLegend>li.Active').removeClass('Active');
      return;
    }

    let x = event.offsetX;
    let y = event.offsetY;
    let globalName = findGLobal(x, y);
    if (globalName !== '') {
      highlightGlobal(globalName);
    }
  });

  this.initWS();
};

MapViewer.prototype.initWS = function() {
  var self = this;

  self.app.ws.bind('blocks_map', function(data) {
    self.loadMap(data);
  });

  // Progress of the `blocksmap` scan that the server runs in the background.
  self.app.ws.bind('map_progress', function(info) {
    if (!self.pending) return;
    var text = info.phase === 'walk' ? 'Following the globals' : 'Reading block headers';
    var fraction = info.total > 0 ? info.done / info.total : 0;
    self.showProgress(text, fraction, info.total > 0 ? info.done + ' / ' + info.total + ' blocks' : '');
  });

  self.app.ws.bind('map_done', function(data) {
    if (!self.pending) return;
    self.pending = false;
    var ticket = self.ticket;
    self.showProgress('Loading the map', 1, '');
    $.ajax({ url: 'rest/map', type: 'GET', data: { job: data.job }, dataType: 'json' })
      .done(function(map) {
        if (ticket !== self.ticket) return;
        self.hideProgress();
        self.render(map, self.blocks);
      })
      .fail(function() {
        if (ticket !== self.ticket) return;
        self.showProgress('Could not load the map', 0, '');
      });
  });

  self.app.ws.bind('map_error', function(data) {
    if (!self.pending) return;
    self.pending = false;
    self.showProgress('Scan failed: ' + (data && data.message ? data.message : 'unknown error'), 0, '');
  });

  // The server has no `blocksmap`: collect the map block by block, as before.
  self.app.ws.bind('map_unavailable', function() {
    if (!self.pending) return;
    self.pending = false;
    self.hideProgress();
    self.getOverWebSocket(self.directory, self.blocks);
  });
};

MapViewer.prototype.showProgress = function(text, fraction, detail) {
  this.progressBlock.show();
  this.progressBlock.find('.text').text(text);
  this.progressBlock.find('.detail').text(detail || '');
  this.progressBlock.find('.bar > div').css('width', Math.round(Math.min(Math.max(fraction, 0), 1) * 100) + '%');
};

MapViewer.prototype.hideProgress = function() {
  this.progressBlock.hide();
};

/** Draws a map that `blocksmap` produced (plain, or grouped for large databases). */
MapViewer.prototype.render = function(map, blocks) {
  this.group = map.group || 1;
  this.initCanvas(map.cells || map.blocks || blocks);
  this.initColors(
    map.globals.map(function(g) {
      return { print: '^' + g.global };
    })
  );
  this.loadMap(map.globals);
};

MapViewer.prototype.loadMap = function(data) {
  var self = this;
  try {
    var cols = this.canvas.width / this.cellSize;
    $.each(data, function(i, glob) {
      var globalName = '^' + glob.global;
      var legend = self.legend[globalName];
      if (!legend) {
        return;
      }
      var colors = self.colors[globalName] || [255, 255, 255];
      if (!colors) {
        return;
      }
      var count = parseInt(legend.attr('data-count')) || 0;
      var globalFill = parseInt(legend.attr('data-fill')) || 0;
      count += glob.blocks.length * self.group;
      legend.attr('data-count', count);
      legend.css('order', count);
      var canvas = self.canvases[globalName] || self.canvas;
      var context = canvas.getContext('2d');
      $.each(glob.blocks, function(j, blockInfo) {
        var block = blockInfo[0];
        globalFill += parseInt(blockInfo[1]);
        var fill = Math.max(Math.ceil(parseInt(blockInfo[1]) / 10), 2) / 10;
        var x = block % cols;
        x = x === 0 ? cols : x;
        var y = Math.ceil(block / cols);
        context.fillStyle = 'rgba( ' + colors[0] + ', ' + colors[1] + ', ' + colors[2] + ', 0.5)';
        context.fillRect((x - 1) * self.cellSize, (y - 1) * self.cellSize, self.cellSize, self.cellSize);

        context.fillStyle = '#' + rgbToHex(colors[0], colors[1], colors[2]);
        context.fillRect((x - 1) * self.cellSize, (y - 1) * self.cellSize, self.cellSize, self.cellSize * fill);
      });
      globalFill = Math.ceil(globalFill / (glob.blocks.length + 1));
      legend.attr('data-fill', globalFill);
    });
  } catch (ex) {}
};

MapViewer.prototype.reset = function() {
  var self = this;
  if (this.pending) {
    // The server stops the scan and removes what it left behind.
    this.pending = false;
    try {
      this.app.ws.send('map_cancel', {});
    } catch (e) {}
  }
  this.group = 1;
  this.hideProgress();
  this.context.clearRect(0, 0, this.canvas.width, this.canvas.height);
  this.legendBlock.empty();
  this.colors = [];
  this.globals = [];
  this.legend = [];
  for (var globalName in this.canvases) {
    if (this.canvases.hasOwnProperty(globalName)) {
      var canvas = this.canvases[globalName];
      delete self.canvases[globalName];
      $(canvas).remove();
    }
  }
};

MapViewer.prototype.get = function(directory, blocks) {
  var self = this;
  this.reset();
  this.directory = directory;
  this.blocks = blocks;
  // A slow answer for a database that is no longer selected must not be drawn.
  var ticket = (this.ticket = (this.ticket || 0) + 1);

  // Best: the server scans in the background with `blocksmap` and reports progress over the
  // WebSocket (large databases take a while).
  if (this.app.ws.isOpen()) {
    this.pending = true;
    this.showProgress('Starting', 0, '');
    this.app.ws.send('map_start', { directory: directory, maxCells: this.maxCells });
    return;
  }

  // The socket is not ready yet: ask for the whole map in one request, without progress.
  $.ajax({
    url: 'rest/map',
    type: 'GET',
    data: { directory: directory, maxCells: this.maxCells },
    dataType: 'json'
  })
    .done(function(map) {
      if (ticket !== self.ticket) return;
      self.render(map, blocks);
    })
    .fail(function() {
      if (ticket !== self.ticket) return;
      self.getOverWebSocket(directory, blocks);
    });
};

/** The old way: walk the blocks through IRIS. Used when `blocksmap` is not available. */
MapViewer.prototype.getOverWebSocket = function(directory, blocks) {
  var self = this;
  this.app.load(
    'rest/block/3',
    {
      directory: directory
    },
    function(blockData) {
      self.initCanvas(blocks);
      self.initColors(blockData.nodes);
      self.app.ws.send('blocks_map', {
        directory: directory
      });
    }
  );
};

MapViewer.prototype.initCanvas = function(blocks) {
  this.canvasWidth = $(this.canvas).width();
  var canvasHeight = (this.canvasWidth / 4) * 3;
  this.cellSize = Math.floor(Math.sqrt((this.canvasWidth * canvasHeight) / blocks));
  this.cellSize = this.cellSize > this.maxCellSize ? this.maxCellSize : this.cellSize;
  this.cellSize = this.cellSize < this.minCellSize ? this.minCellSize : this.cellSize;
  this.cols = Math.ceil(this.canvasWidth / this.cellSize);
  var rows = Math.ceil(blocks / this.cols);
  var width = this.cols * this.cellSize;
  var height = rows * this.cellSize;

  this.canvas.width = width;
  this.canvas.height = height;
  $('#map .mask')
    .width(width)
    .height(height);

  for (var x = 0; x <= width; x += this.cellSize) {
    this.context.moveTo(x, 0);
    this.context.lineTo(x, height);
  }

  for (var x = 0; x <= height; x += this.cellSize) {
    this.context.moveTo(0, x);
    this.context.lineTo(width, x);
  }

  this.context.strokeStyle = 'rgba(222, 222, 222, 255)';
  this.context.stroke();
};

MapViewer.prototype.initColors = function(globals) {
  var self = this;
  var maxCount = globals.length;
  $.each(globals, function(i, node) {
    var ksi = i / maxCount;
    var c_red, c_blue, c_green;
    if (ksi < 0.5) {
      c_red = ksi * 2;
      c_blue = (0.5 - ksi) * 2;
    } else {
      c_red = (1.0 - ksi) * 2;
      c_blue = (ksi - 0.5) * 2;
    }

    if (ksi >= 0.3 && ksi < 0.8) {
      c_green = (ksi - 0.3) * 2;
    } else if (ksi < 0.3) {
      c_green = (0.3 - ksi) * 2;
    } else {
      c_green = (1.3 - ksi) * 2;
    }

    c_red = Math.trunc(c_red * 255);
    c_green = Math.trunc(c_green * 255);
    c_blue = Math.trunc(c_blue * 255);
    var globalName = node.print;
    self.colors[globalName] = [c_red, c_green, c_blue];
    self.globals[[c_red, c_green, c_blue]] = globalName;
    self.canvases[globalName] = $('<canvas>')
      .attr('width', self.canvas.width)
      .attr('height', self.canvas.height)
      .prependTo(self.canvas.parentElement)
      .get(0);
    // var context = self.canvases[globalName].getContext('2d')
    // context.fillStyle = '#' + rgbToHex(c_red, c_green, c_blue)
    self.legend[globalName] = $('<li>')
      .text(globalName)
      .attr('data-count', 0)
      .attr('data-fill', 0)
      .prepend(
        $('<span>')
          .addClass('legend')
          .css('background-color', '#' + rgbToHex(c_red, c_green, c_blue))
      )
      .appendTo(self.legendBlock);
  });
};

function rgbToHex(r, g, b) {
  if (r > 255 || g > 255 || b > 255) throw 'Invalid color component';
  return (((r << 16) | (g << 8) | b) + 0x1000000).toString(16).substr(-6);
}

module.exports = MapViewer;
